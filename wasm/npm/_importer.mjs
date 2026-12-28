// Importer machinery for the `sasso` npm package.
//
// wasm has no filesystem, so every `@use`/`@forward`/`@import` is resolved here
// in JS and bridged into the engine through the wasm host functions (see
// `_loader.mjs`). This module provides the two resolver kinds sasso merges into
// one chain per compile:
//
//   • a Node-fs importer (`makeFsImporter`) for `loadPaths` and relative-to-
//     containing-file resolution — a faithful JS port of the dart-sass
//     partial / index / import-only precedence in `../../src/importer.rs`; it
//     also records which loads came through a load path (`quietDeps`); and
//   • a bridge (`normalizeImporter`) for user-supplied dart-sass *modern*
//     importers — both `{ canonicalize, load }` Importers and `{ findFileUrl }`
//     FileImporters.
//
// The internal resolver interface is string-based and MAYBE-ASYNC:
//   canonicalize(url, fromImport, containingHref|null) -> canonicalHref|null (or a Promise of it)
//   load(canonicalHref) -> { contents, syntax: 0|1|2, sourceMapUrl: string|null } | null (or a Promise)
// `syntax`: 0 = SCSS, 1 = indented `.sass`, 2 = plain CSS.
//
// In sync mode (`compileString`/`compile`) a user importer that returns a
// Promise throws a clear error — the sync engine cannot await. In async mode
// results stay PLAIN VALUES whenever the user callback returned one and become
// Promises only when it actually returned a thenable: the asyncify engine
// delivers a plain value without suspending (`_loader.mjs` `asyncHostFn`), so
// keeping sync resolutions synchronous is a performance contract, not style.

import { existsSync, readFileSync, statSync } from "node:fs";
import { pathToFileURL, fileURLToPath } from "node:url";
import * as nodePath from "node:path";
import { canonicalFsPath } from "./_realpath.mjs";

export { canonicalFsPath };
import { decodeUtf8 } from "./_utf8.mjs";

import { syntaxCode, syntaxForPath } from "./_syntax.mjs";

// Re-exported: `_loader.mjs` reads entry files with it too.
export { decodeUtf8 };
// Re-exported for `_loader.mjs`, which names a syntax the same way.
export { syntaxCode, syntaxForPath };

export function isThenable(x) {
  return x != null && typeof x.then === "function";
}

const ASYNC_UNSUPPORTED =
  "sasso: asynchronous importers are not supported — the wasm engine is " +
  "synchronous, so importer callbacks must return synchronously (even under " +
  "compileStringAsync).";

/**
 * Most probes miss: one Lichess entry point makes ~980 of them, and ~850 name a
 * file that is not there. A throwing `statSync` builds an ENOENT Error with a
 * stack trace for each, which was a quarter of that compile's CPU time on the
 * wasm engine. `throwIfNoEntry: false` returns undefined for ENOENT instead; the
 * rarer errors (ENOTDIR, EACCES) still throw, and still mean "not a file".
 */
function isFile(p) {
  try {
    return statSync(p, { throwIfNoEntry: false })?.isFile() ?? false;
  } catch {
    return false;
  }
}

// --- dart-sass filesystem resolution (port of src/importer.rs) -------------

/**
 * Split and lexically normalize an import path, preserving POSIX (`/`),
 * Windows drive (`C:/`) and UNC (`//host/share/`) roots.
 */
export function splitImportPath(rawPath, win32 = process.platform === "win32") {
  const p = win32 ? rawPath.replace(/\\/g, "/") : rawPath;
  let root = "";
  let rest = p;
  if (win32) {
    const unc = /^\/\/[^/]+\/[^/]+(\/|$)/.exec(p);
    if (unc) {
      root = unc[0].endsWith("/") ? unc[0] : unc[0] + "/";
      rest = p.slice(unc[0].length);
    } else if (/^[a-z]:\//i.test(p)) {
      root = p.slice(0, 3);
      rest = p.slice(3);
    }
  }
  if (!root && p.startsWith("/")) {
    root = "/";
    rest = p.slice(1);
  }
  const out = [];
  for (const seg of rest.split("/")) {
    if (seg === "" || seg === ".") continue;
    if (seg === "..") {
      if (out.length && out[out.length - 1] !== "..") out.pop();
      else if (!root) out.push("..");
    } else {
      out.push(seg);
    }
  }
  const file = out.pop() ?? ".";
  const subDir = root ? root + out.join("/") : out.join("/");
  return { absolute: root !== "", subDir, file };
}

/**
 * `path` as dart shows it in a message: relative to the working directory,
 * unless that takes more segments than the absolute path (`pretty` in
 * ../../core/src/pathstyle.rs).
 */
function prettyPath(path) {
  const abs = canonicalFsPath(path);
  let rel;
  try {
    rel = nodePath.relative(canonicalFsPath(process.cwd()), abs);
  } catch {
    return abs; // the working directory is gone
  }
  const count = (p) => p.split(nodePath.sep).length;
  return count(rel) > count(abs) ? abs : rel;
}

// One precedence tier: the single match, or `null` for none. More than one is
// dart's error; reporting a miss would let a later importer answer with a
// different file.
function tierExact(dir, stem, exts, importOnly) {
  const found = [];
  const suffix = importOnly ? ".import" : "";
  for (const ext of exts) {
    for (const name of [`_${stem}${suffix}.${ext}`, `${stem}${suffix}.${ext}`]) {
      const cand = nodePath.join(dir, name);
      if (isFile(cand)) found.push(cand);
    }
  }
  if (found.length === 0) return null;
  if (found.length > 1) {
    throw new Error(["It's not clear which file to import. Found:", ...found.map(prettyPath)].join("\n  "));
  }
  return found[0];
}

function tierWithExtensions(dir, stem, importOnly) {
  return tierExact(dir, stem, ["sass", "scss"], importOnly);
}

// Resolve `path` against `base` following dart-sass precedence. Returns an
// absolute path or `null` (not found here), and throws for an ambiguous match.
function resolveInBase(base, path, allowImportOnly) {
  const { absolute, subDir, file } = splitImportPath(path);
  // An absolute path (`@use "/x/y"`, `C:/x/y`, `\\server\share\x`) replaces the base.
  const dir = absolute ? subDir : subDir ? nodePath.join(base, subDir) : base;

  // Explicit `.css`: only the plain-CSS candidate.
  if (file.endsWith(".css")) {
    return tierExact(dir, file.slice(0, -4), ["css"], false);
  }

  // Explicit `.scss`/`.sass`: only that extension (+ import-only override).
  const explicitExt = [".scss", ".sass"].find((e) => file.endsWith(e));
  if (explicitExt) {
    const stem = file.slice(0, -explicitExt.length);
    const ext = explicitExt.slice(1);
    if (allowImportOnly) {
      const r = tierExact(dir, stem, [ext], true);
      if (r) return r;
    }
    return tierExact(dir, stem, [ext], false);
  }

  // Extensionless: scss/sass equal precedence, then css, then index dirs.
  const nonIndex = [];
  if (allowImportOnly) nonIndex.push([file, true]);
  nonIndex.push([file, false]);
  for (const [stem, importOnly] of nonIndex) {
    const r = tierWithExtensions(dir, stem, importOnly);
    if (r) return r;
  }

  const cssr = tierExact(dir, file, ["css"], false);
  if (cssr) return cssr;

  const indexDir = nodePath.join(dir, file);
  const indexModes = allowImportOnly ? [true, false] : [false];
  for (const importOnly of indexModes) {
    const r = tierWithExtensions(indexDir, "index", importOnly);
    if (r) return r;
  }

  return null;
}

/**
 * The canonical URL for a resolved path: absolute, lexically normalized, and
 * (on Windows and macOS) resolved to its real on-disk casing without following
 * symlinks, matching `canonicalize_path` in `../../core/src/importer.rs`.
 * Two spellings of one file (`a.scss`, `./a.scss`, `dir/../a.scss`, or
 * differently cased spellings on case-insensitive volumes) share one module —
 * while symlinks stay unresolved so a source map names the link path.
 */
function canonicalHrefFor(path, cache = null) {
  return pathToFileURL(canonicalFsPath(path, cache)).href;
}

/** Read a resolved file as an importer result (`null` if it vanished). */
function loadFsPath(path) {
  let bytes;
  try {
    bytes = readFileSync(path);
  } catch (e) {
    if (e && e.code === "ENOENT") return null; // raced between resolve and load
    throw new Error(`Cannot read ${path}: ${e && e.message ? e.message : e}`);
  }
  const contents = decodeUtf8(bytes);
  // The wording the binary's importer uses for the same refusal, so the two
  // engines answer a build script the same way.
  if (contents === null) throw new Error(`Cannot read ${path}: stream did not contain valid UTF-8`);
  return { contents, syntax: syntaxForPath(path), sourceMapUrl: null };
}

/**
 * The Node-fs half of the chain: `relative` looks beside the containing file,
 * `canonicalize` in `loadPaths`, both with dart-faithful partial/index/
 * import-only precedence. They are separate because dart asks the user's
 * importers in between (see `makeWalk`).
 *
 * Unlike the CLI's FsImporter there is no fallback to the CWD: dart-sass's
 * `compileString` only resolves relative URLs when given a `url` (or via
 * `loadPaths`), so an import with neither simply misses.
 *
 * `deps` collects dart's `quietDeps` provenance, which is about how a file was
 * REACHED, not where it lives: a file found through a load path is a
 * dependency, and so is anything a dependency loads relatively — but a file
 * the entry loads relatively is not, even when it sits under a load path.
 * (Measured against dart-sass 1.104.1 on 2026-09-17; the same rule the native
 * CLI's FsImporter applies in ../../src/importer.rs.)
 */
export function makeFsImporter(loadPaths, deps) {
  const bases = (loadPaths || []).map((p) => String(p));
  const caseCache = new Map();
  return {
    /** Beside `containingHref`, a `file:` URL. */
    relative(url, fromImport, containingHref) {
      let dir;
      try {
        dir = nodePath.dirname(fileURLToPath(containingHref));
      } catch {
        return null; // a file: URL that names no local path
      }
      const r = resolveInBase(dir, url, fromImport);
      if (r === null) return null;
      const href = canonicalHrefFor(r, caseCache);
      if (deps && deps.has(containingHref)) deps.add(href);
      return href;
    },
    canonicalize(url, fromImport) {
      let path = url;
      if (hasUrlScheme(url)) {
        // A load path answers an absolute `file:` URL too, and no other scheme.
        if (!/^file:/i.test(url)) return null;
        try {
          path = fileURLToPath(url);
        } catch {
          return null;
        }
      }
      for (const base of bases) {
        const r = resolveInBase(base, path, fromImport);
        if (r) {
          const href = canonicalHrefFor(r, caseCache);
          if (deps) deps.add(href);
          return href;
        }
      }
      return null;
    },
    load(canonicalHref) {
      let path;
      try {
        path = fileURLToPath(canonicalHref);
      } catch {
        return null;
      }
      return loadFsPath(path);
    },
  };
}

// --- resolution order ------------------------------------------------------

/** Whether `url` is absolute, i.e. carries an RFC 3986 scheme. */
export function hasUrlScheme(url) {
  return /^[a-z][a-z0-9+.-]*:/i.test(url);
}

/**
 * Whether `s` is a URL rather than a raw filesystem path (excludes Windows
 * drive letters like `C:\x`, and `C:/x` on Windows).
 */
export function isUrlNotDrivePath(s, win32 = process.platform === "win32") {
  return hasUrlScheme(s) && !(win32 ? /^[a-z]:[\\/]/i : /^[a-z]:\\/i).test(s);
}

/**
 * `url` resolved against the canonical URL of the file that loads it.
 *
 * WHATWG `URL` refuses a relative reference on an opaque base (`virt:a`), which
 * dart's `Uri.resolve` merges: `b` from `virt:x/a` is `virt:x/b`, and `../b`
 * is `virt:/b` (measured against dart-sass 1.109.0 on 2026-12-27).
 */
export function resolveUrl(url, baseHref) {
  try {
    return new URL(url, baseHref).href;
  } catch {
    const colon = baseHref.indexOf(":");
    const scheme = baseHref.slice(0, colon + 1);
    const rest = baseHref.slice(colon + 1);
    const basePath = rest.replace(/[?#].*$/s, "");
    const lastSlash = basePath.lastIndexOf("/");
    let crossedRoot = false;
    if (lastSlash >= 0 && !url.startsWith("/")) {
      let depth = basePath.slice(0, lastSlash).split("/").length;
      const relPath = url.replace(/[?#].*$/s, "");
      if (relPath) {
        for (const seg of relPath.split("/")) {
          if (seg === ".") continue;
          if (seg === "..") {
            if (depth > 0) depth--;
            if (depth === 0) crossedRoot = true;
          } else {
            depth++;
          }
        }
      }
    }
    // Resolve via WHATWG URL with a synthetic leading `/` so query, fragment,
    // trailing slashes on `.`/`..`, and UTF-8 percent-encoding follow RFC 3986.
    // Keep the `/` only when `url` is root-relative, authority-relative, or a
    // multi-segment opaque base (`virt:x/a`) crossed past its first segment.
    const u = new URL(url, `${scheme}/${rest}`);
    if (u.host || url.startsWith("/") || crossedRoot) {
      return u.href;
    }
    return scheme + u.pathname.slice(1) + u.search + u.hash;
  }
}

/**
 * dart-sass's resolution order, for both engines (`ImportCache.canonicalize`;
 * measured against 1.109.0's JS API, 2026-12-27):
 *
 *   1. a relative url, resolved against the containing file's canonical URL, is
 *      offered to the importer that loaded that file, and to no other — the
 *      filesystem for a file that came from disk, entry included;
 *   2. then the url as written goes to `resolvers` in order.
 *
 * So a user importer cannot take over a file's own sibling, and a file a user
 * importer loaded reaches a sibling on disk only if that importer says so.
 *
 * `baseOf(containingHref, owned)` names the importer for step 1, or `null`.
 * Without a containing URL (an entry with no `url`) it is asked for the url as
 * written.
 * `note(canonicalHref, resolver, containingHref)` records who answered. Maybe-async: the result
 * is a plain value unless a resolver returned a thenable.
 */
export function makeWalk(resolvers, baseOf, note) {
  // Context-independent canonicalize lookups share one memo per resolver (step 1
  // sibling lookups unless `usesContaining`, and step 2 lookups where
  // `containingUrl` is absent/unused). Context-sensitive lookups stay uncached.
  const caches = new Map();
  const cacheFor = (r) => {
    let cache = caches.get(r);
    if (!cache) caches.set(r, (cache = new Map()));
    return cache;
  };
  const askBase = (base, url, fromImport, containing) => {
    if (base.relative) return base.relative(url, fromImport, containing);
    const resolved = containing ? resolveUrl(url, containing) : url;
    const cache = cacheFor(base);
    const includeContaining = !!(containing && base.usesContaining?.(resolved));
    const key = includeContaining
      ? `${fromImport ? 1 : 0}${resolved}\0${containing}`
      : `${fromImport ? 1 : 0}${resolved}`;
    if (!cache.has(key)) {
      cache.set(key, base.canonicalize(resolved, fromImport, includeContaining ? containing : null));
    }
    return cache.get(key);
  };

  const step = (i, url, fromImport, containing, owned) => {
    for (; i < resolvers.length; i++) {
      let r;
      let canon;
      if (i < 0) {
        r = hasUrlScheme(url) ? null : baseOf(containing, owned);
        if (!r) continue;
        canon = askBase(r, url, fromImport, containing);
      } else {
        r = resolvers[i];
        if (r.usesContaining && (!containing || !r.usesContaining(url))) {
          const cache = cacheFor(r);
          const key = `${fromImport ? 1 : 0}${url}`;
          if (!cache.has(key)) cache.set(key, r.canonicalize(url, fromImport, null));
          canon = cache.get(key);
        } else {
          canon = r.canonicalize(url, fromImport, containing);
        }
      }
      if (isThenable(canon)) {
        return canon.then((c) => {
          if (c == null) return step(i + 1, url, fromImport, containing, owned);
          note(c, r, containing);
          return c;
        });
      }
      if (canon != null) {
        note(canon, r, containing);
        return canon;
      }
    }
    return null;
  };
  return (url, fromImport, containing, owned) => step(-1, url, fromImport, containing, owned);
}

// --- user (dart-sass modern) importer bridging -----------------------------

function ctxFor(fromImport, containingHref) {
  return {
    fromImport,
    containingUrl: containingHref ? new URL(containingHref) : undefined,
  };
}

function toHref(urlOrString) {
  return urlOrString instanceof URL ? urlOrString.href : new URL(urlOrString).href;
}

// Settle a possibly-thenable user return into the chain interface. A plain
// value maps through synchronously in BOTH modes — in async mode that lets the
// asyncify engine deliver it without a suspension (the maybe-async contract);
// only an actual thenable becomes a Promise. In sync mode a thenable is a hard
// error (the sync engine can't await it).
function settle(raw, map, async) {
  if (isThenable(raw)) {
    if (!async) throw new Error(ASYNC_UNSUPPORTED);
    return Promise.resolve(raw).then((v) => (v == null ? null : map(v)));
  }
  return raw == null ? null : map(raw);
}

const loadMap = (r) => ({
  contents: r.contents,
  syntax: syntaxCode(r.syntax),
  sourceMapUrl: r.sourceMapUrl != null ? String(r.sourceMapUrl) : null,
});

/** Wrap a user `{ canonicalize, load }` dart-sass Importer (`async` = await Promises). */
function wrapImporter(imp, async) {
  const nonCanonical = [].concat(imp.nonCanonicalScheme ?? []).map((s) => String(s).toLowerCase());
  const usesContaining = (url) =>
    !hasUrlScheme(url) || nonCanonical.includes(url.slice(0, url.indexOf(":")).toLowerCase());
  const checkCanonical = (url) => (raw) => {
    const href = toHref(raw);
    const scheme = href.slice(0, href.indexOf(":")).toLowerCase();
    if (nonCanonical.includes(scheme)) {
      throw new Error(
        `Importer canonicalized ${url} to ${href}, which uses a scheme declared as non-canonical.`,
      );
    }
    return href;
  };
  return {
    usesContaining,
    canonicalize(url, fromImport, containingHref) {
      // dart hands over `containingUrl` only where the answer may depend on it:
      // for a relative url, or a scheme the importer declared non-canonical.
      if (!usesContaining(url)) {
        containingHref = null;
      }
      return settle(imp.canonicalize(url, ctxFor(fromImport, containingHref)), checkCanonical(url), async);
    },
    load(canonicalHref) {
      return settle(imp.load(new URL(canonicalHref)), loadMap, async);
    },
  };
}

/**
 * Wrap a user `{ findFileUrl }` dart-sass FileImporter: `findFileUrl` returns a
 * `file:` URL, which we then resolve on disk with the standard partial/index
 * precedence and read. (`async` = await an async `findFileUrl`.)
 */
function wrapFileImporter(imp, async) {
  const finish = (r, url, fromImport) => {
    if (r == null) return null;
    const fileUrl = r instanceof URL ? r : new URL(r);
    if (fileUrl.protocol !== "file:") {
      throw new Error(`The findFileUrl() must return a URL with scheme file://, was "${url}".`);
    }
    const target = fileURLToPath(fileUrl);
    const resolved = resolveInBase(nodePath.dirname(target), nodePath.basename(target), fromImport);
    return resolved ? canonicalHrefFor(resolved, null) : null;
  };
  return {
    usesContaining: (url) => !/^file:/i.test(url),
    canonicalize(url, fromImport, containingHref) {
      // A `file:` URL is already the answer `findFileUrl` would give, so dart
      // resolves it on disk without asking.
      if (/^file:/i.test(url)) return finish(url, url, fromImport);
      const raw = imp.findFileUrl(url, ctxFor(fromImport, containingHref));
      if (isThenable(raw)) {
        if (!async) throw new Error(ASYNC_UNSUPPORTED);
        return Promise.resolve(raw).then((r) => finish(r, url, fromImport));
      }
      return finish(raw, url, fromImport);
    },
    load(canonicalHref) {
      // `loadFsPath` returns null on ENOENT and throws on a bad read,
      // including invalid UTF-8. A catch here turned that into a miss.
      return loadFsPath(fileURLToPath(canonicalHref));
    },
  };
}

/**
 * Normalize one user importer (Importer or FileImporter) to the chain interface.
 * Pass `async = true` for the asyncified engine (callbacks may return Promises);
 * the default (sync engine) rejects Promises with a clear error.
 */
export function normalizeImporter(imp, async = false) {
  if (imp && typeof imp.canonicalize === "function" && typeof imp.load === "function") {
    return wrapImporter(imp, async);
  }
  if (imp && typeof imp.findFileUrl === "function") {
    return wrapFileImporter(imp, async);
  }
  throw new Error(
    "sasso: each importer must be a dart-sass Importer ({ canonicalize, load }) " +
      "or FileImporter ({ findFileUrl }).",
  );
}
