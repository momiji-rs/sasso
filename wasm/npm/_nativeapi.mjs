// The public API over the native addon: user importers, custom functions and
// the Value engine, on top of `_nativecore.mjs`. Two entries share it:
// `native.mjs` (throws without an addon) and `sasso.node.mjs` (falls back to
// wasm). Importing this file selects nothing: only `createNativeApi` installs
// the addon as the Value engine, so an entry that ends up on wasm keeps wasm's.

import { AsyncLocalStorage } from "node:async_hooks";
import os from "node:os";
import { isAbsolute } from "node:path";
import { pathToFileURL } from "node:url";
import { isThenable, makeWalk, normalizeImporter } from "./_importer.mjs";
import { syntaxCode } from "./_syntax.mjs";
import { deserializeArgs, serializeValue, setEngine } from "./_value.mjs";
import {
  native,
  addonVersion,
  errMessage,
  hasScheme,
  toException,
  dispatchWarn,
  buildCfg,
  entryUrls,
  makeResult,
  entryFor,
} from "./_nativecore.mjs";

/**
 * Containing canonical → href for user importers. Only real containers count:
 * an absolute path (→ file: URL) or a URL with a scheme; anything else (the
 * engine's synthetic entry names) means "no containing url", like wasm.
 *
 * "Absolute" is `node:path`'s — the platform's rule, asked of the platform.
 * Every value reaching here was produced by the addon, whose Rust asked
 * `Path::is_absolute` to build it, so the two agree by construction; a
 * hand-written list of spellings would be a third copy of the rule, and the
 * one it kept leaving out was `\\server\share`, which has neither a leading
 * `/` nor a colon. A UNC-reached file crossed as "no containing url" and
 * every relative `@use` beside it fell through to the load paths.
 */
function containingHref(s) {
  if (s == null || s === "") return null;
  if (hasScheme(s)) return s;
  if (isAbsolute(s)) return pathToFileURL(s).href;
  return null;
}

/**
 * Build the per-compile bridge. In async mode the native side calls it via a
 * ThreadsafeFunction and it ANSWERS through `native.bridgeReply(id, …)`
 * (possibly after awaiting a thenable). In sync mode the native side calls it
 * directly and it RETURNS `[rc, syntax, s1, s2, buf]` — user callbacks must
 * settle synchronously (`normalizeImporter(imp, false)` already throws on a
 * Promise, same contract as the wasm sync path).
 */
function makeBridge(options, asyncMode, stringCompile = null) {
  const resolvers = (options.importers || []).map((i) => normalizeImporter(i, asyncMode));
  const byCanonical = new Map();
  // Only a string compile can have an `importer`; it passes `{ url }`.
  const entryImporter =
    stringCompile && options.importer ? normalizeImporter(options.importer, asyncMode) : null;
  if (entryImporter && stringCompile.url) byCanonical.set(stringCompile.url, entryImporter);
  const callbacks = options.functions ? Object.values(options.functions) : [];
  const logger = options.logger ?? null;

  // USER resolvers only: the native side does the filesystem's part of
  // `makeWalk`'s order around this call, and says (`owned`) whether a user
  // importer loaded the containing file.
  const walk = makeWalk(
    resolvers,
    (containing, owned) => {
      if (owned) return byCanonical.get(containing) ?? null;
      return containing ? null : entryImporter;
    },
    (canon, r) => byCanonical.set(canon, r),
  );

  // kind handlers produce a settled-or-thenable [rc, syntax, s1, s2, buf].
  const handlers = {
    0: (a, b, c) => {
      // `c`: bit 0 = from `@import`, bit 1 = `b` is a user importer's canonical.
      const owned = (c & 2) !== 0;
      const v = walk(a, (c & 1) !== 0, owned ? b : containingHref(b), owned);
      return mapMaybe(v, (canon) => {
        if (canon == null) return [0, 0, null, null, null];
        // The second slot tells the native side the entry's own importer
        // answered, which does not by itself make a file a dependency.
        return [1, byCanonical.get(canon) === entryImporter ? 1 : 0, String(canon), null, null];
      });
    },
    1: (a) => {
      const r = byCanonical.get(a);
      const v = r ? r.load(a) : null;
      return mapMaybe(v, (res) => {
        if (res == null) return [0, 0, null, null, null];
        // Validate BEFORE crossing the bridge: a non-string reaching
        // bridgeReply's Option<String> is a native type error (crashes the
        // TSFN callback); the wasm engine surfaces this as a compile error.
        if (typeof res.contents !== "string") {
          throw new Error("sasso: an importer's load() must return string contents");
        }
        return [1, res.syntax, res.contents, res.sourceMapUrl == null ? null : String(res.sourceMapUrl), null];
      });
    },
    2: (a) => {
      dispatchWarn(logger, JSON.parse(a));
      return null; // no reply expected
    },
    3: (a, b, c, buf) => {
      const fn = callbacks[c];
      if (!fn) throw new Error(`sasso: custom function #${c} is not registered`);
      const r = fn(deserializeArgs(buf ? new Uint8Array(buf) : new Uint8Array(0)));
      if (isThenable(r)) {
        if (!asyncMode) throw new Error("sasso: asynchronous custom functions require compileStringAsync / compileAsync");
        return r.then((v) => {
          if (v == null) throw new Error("sasso: a custom function returned no value");
          return [1, 0, null, null, Buffer.from(serializeValue(v))];
        });
      }
      if (r == null) throw new Error("sasso: a custom function returned no value");
      return [1, 0, null, null, Buffer.from(serializeValue(r))];
    },
  };

  const mapMaybe = (v, f) => (isThenable(v) ? v.then(f) : f(v));
  const errReply = (e) => [-1, 0, errMessage(e), null, null];

  if (!asyncMode) {
    // Direct synchronous call; exceptions map to rc=-1 (never thrown across).
    return (id, kind, a, b, c, buf) => {
      try {
        const out = handlers[kind](a, b, c, buf);
        if (out === null) return [0, 0, null, null, null]; // warn: ignored
        if (isThenable(out)) return errReply(new Error("sasso: importer callbacks must be synchronous on the sync API"));
        return out;
      } catch (e) {
        return errReply(e);
      }
    };
  }
  // Every path MUST reply (a lost reply parks the compile thread), and the
  // reply itself must never throw — a marshal failure falls back to an
  // all-plain-strings error reply.
  const reply = (id, r) => {
    try {
      native.bridgeReply(id, ...sliceReply(r));
    } catch (e) {
      native.bridgeReply(id, -1, 0, `sasso: bridge reply failed to marshal: ${errMessage(e)}`, null, null);
    }
  };
  const owner = { borrowedSlot: null };
  return (id, kind, a, b, c, buf) => {
    if (kind === 2) {
      compileScope.run(undefined, () => {
        try {
          handlers[2](a, b, c, buf);
        } catch {
          // No reply expected for warnings.
        }
      });
      return;
    }
    const token = { active: true, owner };
    const endToken = () => {
      if (!token.active) return;
      token.active = false;
      const slot = owner.borrowedSlot;
      if (slot && slot.token === token && slot.mode === "borrowed") {
        // An unawaited borrowed compile outlived its callback: the parent is
        // about to resume, so count the survivor in activeCompiles and keep
        // the owner's borrow slot occupied until it settles.
        slot.mode = "promoted";
        activeCompiles++;
      }
    };
    let out;
    try {
      out = compileScope.run(token, () => handlers[kind](a, b, c, buf));
    } catch (e) {
      endToken();
      reply(id, errReply(e));
      return;
    }
    if (out === null) {
      endToken();
      return;
    }
    if (isThenable(out)) {
      out.then(
        (r) => {
          endToken();
          reply(id, r);
        },
        (e) => {
          endToken();
          reply(id, errReply(e));
        },
      );
      return;
    }
    endToken();
    reply(id, out);
  };
}

const sliceReply = (r) => [r[0], r[1], r[2] ?? null, r[3] ?? null, r[4] ?? null];

// --------------------------------------------------------- dart-sass modern API

/** A string compile's config: the only kind that can have an `importer`. */
function stringCfg(options, urlForCore) {
  const cfg = buildCfg(options, syntaxCode(options.syntax), urlForCore);
  if (options.importer) cfg.hasUserImporters = cfg.entryImporter = true;
  return cfg;
}

function compileString(source, options = {}) {
  if (typeof source !== "string") {
    throw new TypeError("compileString(source): source must be a string");
  }
  const { origHref, urlForCore } = entryUrls(options.url);
  const cfg = stringCfg(options, urlForCore);
  const bridge = makeBridge(options, false, { url: urlForCore });
  let nat;
  try {
    nat = native.compileStringSync(source, cfg, bridge);
  } catch (e) {
    throw toException(e, origHref, urlForCore);
  }
  return makeResult(nat, origHref);
}

async function compileStringAsync(source, options = {}) {
  if (typeof source !== "string") {
    throw new TypeError("compileStringAsync(source): source must be a string");
  }
  const { origHref, urlForCore } = entryUrls(options.url);
  const cfg = stringCfg(options, urlForCore);
  const bridge = makeBridge(options, true, { url: urlForCore });
  return runQueued(async () => {
    let nat;
    try {
      nat = await native.compileStringAsync(source, cfg, bridge);
    } catch (e) {
      throw toException(e, origHref, urlForCore);
    }
    return makeResult(nat, origHref);
  });
}

function compile(path, options = {}) {
  const { source, entryHref, syntax } = entryFor(path, options);
  const cfg = buildCfg(options, syntax, entryHref);
  const bridge = makeBridge(options, false);
  let nat;
  try {
    nat = native.compileStringSync(source, cfg, bridge);
  } catch (e) {
    throw toException(e, entryHref, entryHref);
  }
  return makeResult(nat, entryHref);
}

async function compileAsync(path, options = {}) {
  return runQueued(async () => {
    const { source, entryHref, syntax } = entryFor(path, options);
    const cfg = buildCfg(options, syntax, entryHref);
    const bridge = makeBridge(options, true);
    let nat;
    try {
      nat = await native.compileStringAsync(source, cfg, bridge);
    } catch (e) {
      throw toException(e, entryHref, entryHref);
    }
    return makeResult(nat, entryHref);
  });
}

const defaultCores =
  typeof os.availableParallelism === "function" ? os.availableParallelism() : Math.max(1, os.cpus().length);
// Each concurrent native compile spawns an 8 MiB stack OS thread and leases
// one of core/src/arena.rs's MAX_ARENAS=128 slots (2 GiB virtual each).
// 2x cores (clamped to [8, 64]) keeps cores busy across async-importer waits
// without unbounded thread/address-space growth under bundler fan-outs.
let maxConcurrent = Math.max(8, Math.min(64, defaultCores * 2));
let activeCompiles = 0;
const compileWaiters = [];
// Marks active async-compile bridge callbacks with a lifetime token so awaited
// nested compiles can borrow one slot without deadlocking while detached timers
// or sibling fan-outs stay bounded.
const compileScope = new AsyncLocalStorage();

function dispatch() {
  // 1. Hand out available normal slots in FIFO order, including to nested
  //    waiters queued behind a sibling's borrowed slot.
  while (compileWaiters.length > 0 && activeCompiles < maxConcurrent) {
    const w = compileWaiters.shift();
    activeCompiles++;
    w.resolve({ mode: "top" });
  }
  // 2. When normal slots are full, hand any free per-compile borrow slot to
  //    the first waiting compile whose callback token is still active.
  for (let i = 0; i < compileWaiters.length; ) {
    const w = compileWaiters[i];
    if (w.token && w.token.active && w.token.owner.borrowedSlot === null) {
      compileWaiters.splice(i, 1);
      const slot = { mode: "borrowed", owner: w.token.owner, token: w.token };
      w.token.owner.borrowedSlot = slot;
      w.resolve(slot);
    } else {
      i++;
    }
  }
}

async function runQueued(fn) {
  const token = compileScope.getStore() ?? null;
  let slot;
  if (activeCompiles < maxConcurrent) {
    activeCompiles++;
    slot = { mode: "top" };
  } else if (token && token.active && token.owner.borrowedSlot === null) {
    slot = { mode: "borrowed", owner: token.owner, token };
    token.owner.borrowedSlot = slot;
  } else {
    slot = await new Promise((resolve) => compileWaiters.push({ token, resolve }));
  }
  try {
    return await compileScope.run(undefined, fn);
  } finally {
    if (slot.mode === "borrowed") {
      if (slot.owner.borrowedSlot === slot) slot.owner.borrowedSlot = null;
    } else if (slot.mode === "promoted") {
      if (slot.owner.borrowedSlot === slot) slot.owner.borrowedSlot = null;
      activeCompiles--;
    } else {
      activeCompiles--;
    }
    dispatch();
  }
}

/**
 * Tune runtime behavior: `asyncInstances` caps concurrent async compiles on
 * native as well (default `2 * cores`, clamped to 8..64); `arenaMiB` is a
 * wasm-only knob and ignored here.
 */
function configure(options = {}) {
  if (Number.isFinite(options.asyncInstances)) {
    maxConcurrent = Math.max(1, Math.floor(options.asyncInstances));
    dispatch();
  }
}

function initCompiler() {
  return { compile, compileString, dispose() {} };
}
async function initAsyncCompiler() {
  return { compileAsync, compileStringAsync, async dispose() {} };
}

/** The API, with the addon as its engine. Call only after `loadNative()` returned `null`. */
export function createNativeApi() {
  // Route the Value-method engine (SassNumber.convert, SassColor.toSpace, …)
  // through the native valueOp. Module-global by design (same caveat as the
  // wasm entries: in a process importing several sasso entries, the last import
  // wins the engine slot — all engines are equivalent).
  setEngine((op, argsBytes) => {
    try {
      return new Uint8Array(native.valueOp(op, Buffer.from(argsBytes)));
    } catch (e) {
      throw new Error(e.message);
    }
  });
  return {
    compile,
    compileAsync,
    compileString,
    compileStringAsync,
    initCompiler,
    initAsyncCompiler,
    configure,
    // The addon's own `nativeVersion()` is `napi/Cargo.toml`'s version, which is
    // not the released one and reads here as though it were; prefer the platform
    // package's, and keep the old field for a dev build that has no manifest.
    info: `dart-sass\t1.101.0\t(sasso-native ${addonVersion ?? native.nativeVersion()})\t[Rust native]`,
  };
}
