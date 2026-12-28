// Which importer is asked for what, in which order: dart-sass's behaviour as a
// table, checked against every engine (wasm/test.mjs and napi/test.mjs).
//
// `importer_order.json` is dart-sass 1.109.0's output, captured 2026-12-27.
// Never edit it by hand; recapture with the pinned dart-sass:
//   node wasm/importer_order.mjs <dir>/node_modules/sass/sass.node.mjs
//
// Each case records the CSS (or the error), `loadedUrls`, and every importer
// call: `A?url` is a canonicalize/findFileUrl, ` imp` = from `@import`, ` in X`
// = its containingUrl, ` =>Y` = its answer, `A!url` a load, `W` a warning.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const GOLDEN = new URL("./importer_order.json", import.meta.url);

const FILES = {
  "_sib.scss": ".sib{a:fs}",
  "_relsib.scss": '@use "sib";',
  "_relsib_imp.scss": '@import "sib";',
  "_replay_a.scss": ".disk-a{x:1}",
  "_sib2.scss": ".sib2{from:disk}",
  "entry.scss": '@use "sib";',
  "_amb.scss": ".amb{a:partial}",
  "amb.scss": ".amb{a:plain}",
  "lp/_amb.scss": ".amb{a:lp}",
  "lp/_lponly.scss": ".lponly{a:lp}",
  "lp/_lprel.scss": '@use "lpsib";',
  "lp/_lpsib.scss": ".lpsib{a:lp}",
};

// Importers that answer from a table and log what they were asked.
const makeImporters = (short) => ({
  // { requested url: [canonical, contents] }
  mk: (name, files, log) => ({
    canonicalize(url, c) {
      const r = url in files ? new URL(files[url][0]) : null;
      log.push(`${name}?${short(url)}${c.fromImport ? " imp" : ""}${c.containingUrl ? " in " + short(c.containingUrl) : ""}${r ? " =>" + short(r) : ""}`);
      return r;
    },
    load(canonical) {
      log.push(`${name}!${short(canonical)}`);
      const hit = Object.values(files).find((f) => f[0] === canonical.href);
      return hit && { contents: hit[1], syntax: "scss" };
    },
  }),
  // { requested url: file: url }
  ff: (name, map, log) => ({
    findFileUrl(url, c) {
      const r = url in map ? new URL(map[url]) : null;
      log.push(`${name}?${short(url)}${c.containingUrl ? " in " + short(c.containingUrl) : ""}${r ? " =>" + short(r) : ""}`);
      return r;
    },
  }),
});

// `B` is the fixture directory's url, `LP`/`FS` its paths. `WARN` logs warnings.
const makeCases = ({ mk, ff }, B, ent, FS, LP) => ({
  // file loaded by user importer with file: canonical, relative sibling exists on disk
  fileCanonSib:l=>['@use "~a" as a;',{importers:[mk('A',{'~a':[B+'_a.scss','@use "sib";']},l)]}],
  fileCanonSibImport:l=>['@import "~a";',{importers:[mk('A',{'~a':[B+'_a.scss','@import "sib";']},l)]}],
  fileCanonSibLP:l=>['@use "~a" as a;',{importers:[mk('A',{'~a':[B+'_a.scss','@use "lponly";']},l)],loadPaths:[LP]}],
  virtRel:l=>['@use "virt:a" as z;',{importers:[mk('A',{'virt:a':['virt:/d/a','@use "b" as q;'],'virt:/d/b':['virt:/d/b','.b{c:d}']},l)]}],
  virtRelSecond:l=>['@use "virt:a" as z;',{importers:[mk('A',{},l),mk('B',{'virt:a':['virt:/d/a','@use "b" as q;'],'virt:/d/b':['virt:/d/b','.b{c:d}']},l)]}],
  virtMissThenOther:l=>['@use "virt:a" as z;',{importers:[mk('A',{'b':['wirt:b','.w{c:d}']},l),mk('B',{'virt:a':['virt:/d/a','@use "b" as q;']},l)]}],
  opaque:l=>['@use "virt:a" as z;',{importers:[mk('A',{'virt:a':['virt:a','@use "b" as q;'],'b':['virt:b','.b{c:d}']},l)]}],
  fsEntryUserAlso:l=>['@use "sib";',{url:new URL(ent),importers:[mk('A',{'sib':['virt:sib','.sib{a:user}']},l)]}],
  fsEntryMissUser:l=>['@use "nope";',{url:new URL(ent),importers:[mk('A',{'nope':['virt:nope','.nope{a:user}']},l)]}],
  path:l=>['PATH',{importers:[mk('A',{'sib':['virt:sib','.sib{a:user}']},l)]}],
  fsNested:l=>['@use "relsib";',{url:new URL(ent),importers:[mk('A',{'sib':['virt:sib','.sib{a:user}']},l)]}],
  lpNested:l=>['@use "lprel";',{loadPaths:[LP],importers:[mk('A',{'lpsib':['virt:sib','.sib{a:user}']},l)]}],
  entryImporter:l=>['@use "b";',{url:new URL('virt:/d/a'),importer:mk('E',{'virt:/d/b':['virt:/d/b','.b{c:d}']},l),importers:[mk('A',{'b':['wirt:b','.w{c:d}']},l)]}],
  entryImporterMiss:l=>['@use "sib";',{url:new URL(ent),importer:mk('E',{},l),importers:[mk('A',{},l)]}],
  entryImporterMiss2:l=>['@use "sib";',{url:new URL(ent),importer:mk('E',{},l),importers:[mk('A',{sib:['virt:s','.s{a:user}']},l)]}],
  entryUrlNonFile:l=>['@use "b";',{url:new URL('virt:/d/a'),importers:[mk('A',{'b':['wirt:b','.w{c:d}']},l)]}],
  entryFF:l=>['@use "sib";',{url:new URL(ent),importer:ff('E',{},l)}],
  ffSib:l=>['@use "~a" as a;',{importers:[ff('F',{'~a':B+'relsib'},l)]}],
  ffSibUser:l=>['@use "~a" as a;',{importers:[mk('A',{sib:['virt:sib','.sib{a:user}']},l),ff('F',{'~a':B+'relsib'},l)]}],
  abs:l=>[`@use "${B}sib";`,{importers:[mk('A',{},l)]}],
  absNoImp:l=>[`@use "${B}sib";`,{}],
  absFromFs:l=>[`@use "${B}relsib";`,{url:new URL(ent),importers:[mk('A',{},l)]}],
  absFromUser:l=>['@use "~a" as a;',{importers:[mk('A',{'~a':['virt:/d/a',`@use "${B}sib";`]},l)]}],
  dotdot:l=>['@use "virt:a" as z;',{importers:[mk('A',{'virt:a':['virt:/d/e/a','@use "../b" as q;'],'virt:/d/b':['virt:/d/b','.b{c:d}']},l)]}],
  loadCss:l=>['@use "sass:meta"; @use "~a" as a;',{importers:[mk('A',{'~a':[B+'_a.scss','@use "sass:meta"; @include meta.load-css("sib");']},l)]}],
  twice:l=>['@use "~a" as a; @use "~b" as b;',{importers:[mk('A',{'~a':[B+'_a.scss','@use "~c" as c;'],'~b':[B+'_b.scss','@use "~c" as c;'],'~c':[B+'_c.scss','.c{a:b}']},l)]}],
  sameSrcTwoOwners:l=>['@use "~a" as a; @use "relsib";',{url:new URL(ent),importers:[mk('A',{'~a':[B+'_relsib.scss','@use "sib" as s;']},l)]}],
  lpAfterUser:l=>['@use "~a" as a;',{importers:[mk('A',{'~a':['virt:/d/a','@use "lponly";']},l)],loadPaths:[LP]}],
  lpVsUser:l=>['@use "lponly";',{importers:[mk('A',{lponly:['virt:l','.u{a:b}']},l)],loadPaths:[LP]}],
  fileCanonVsLP:l=>['@use "~a" as a;',{importers:[mk('A',{'~a':[B+'_a.scss','@use "sib";']},l)],loadPaths:[FS]}],
  absLP:l=>[`@use "${B}sib";`,{loadPaths:[LP]}],
  absFF:l=>[`@use "${B}sib";`,{importers:[ff('F',{},l)]}],
  absFFmiss:l=>[`@use "${B}nope";`,{importers:[ff('F',{},l)]}],
  virtFF:l=>['@use "virt:zz" as z;',{importers:[ff('F',{'virt:zz':B+'sib'},l)]}],
  rootPath:l=>[`@use "${new URL(B).pathname}sib";`,{url:new URL(ent)}],
  rootPathLP:l=>[`@use "${new URL(B).pathname}sib";`,{loadPaths:[LP]}],
  rootPathUser:l=>['@use "~a" as a;',{importers:[mk('A',{'~a':[B+'_a.scss','@use "/x/y";'],'file:///x/y':['file:///x/y.scss','.y{a:b}']},l)]}],
  opaqueSlash:l=>['@use "virt:x/y" as z;',{importers:[mk('A',{'virt:x/y':['virt:x/y','@use "../b" as q;'],'virt:b':['virt:b','.b{c:d}']},l)]}],
  opaqueSib:l=>['@use "virt:x/y" as z;',{importers:[mk('A',{'virt:x/y':['virt:x/y','@use "b/c" as q;'],'virt:x/b/c':['virt:x/b/c','.b{c:d}']},l)]}],
  host:l=>['@use "virt://h/x/y" as z;',{importers:[mk('A',{'virt://h/x/y':['virt://h/x/y','@use "b c" as q;'],'virt://h/x/b%20c':['virt://h/x/bc','.b{c:d}']},l)]}],
  chain3:l=>['@use "virt:/d/a" as z;',{importers:[mk('A',{'virt:/d/a':['virt:/d/a','@use "e/b" as q;'],'virt:/d/e/b':['virt:/d/e/b','@use "c" as r;'],'virt:/d/e/c':['virt:/d/e/c','.c{c:d}']},l)]}],
  sameSrcImport:l=>['@import "~a"; @import "relsib";',{url:new URL(ent),importers:[mk('A',{'~a':[B+'_relsib.scss','@import "sib";'],[B+'sib']:['virt:s','.u{a:b}']},l)]}],
  nonCanon:l=>{const a=mk('A',{'virt:b':['wirt:b','.b{c:d}']},l);a.nonCanonicalScheme='virt';return ['@use "virt:b" as z;',{url:new URL(ent),importers:[a]}]},
  forward:l=>['@forward "~a";',{importers:[mk('A',{'~a':[B+'_a.scss','@forward "sib";']},l)]}],
  quiet:l=>['@use "~a" as a;',{quietDeps:true,importers:[mk('A',{'~a':['virt:/d/a','@use "b"; .a{b:c}'],'virt:/d/b':['virt:/d/b','.b{c:lighten(red,1%)}']},l)]}],
  cssImp:l=>['@use "sib";',{url:new URL(B+'sub/x.scss'),importers:[mk('A',{},l)]}],
  virtFFin:l=>['@use "virt:zz" as z;',{url:new URL(ent),importers:[ff('F',{'virt:zz':B+'sib'},l)]}],
  nonCanonArr:l=>{const a=mk('A',{'virt:b':['wirt:b','.b{c:d}']},l);a.nonCanonicalScheme=['zz','virt'];return ['@use "virt:b" as z;',{url:new URL(ent),importers:[a]}]},
  absWithUrlLP:l=>[`@use "${B}sib";`,{url:new URL(B+'sub/z.scss'),loadPaths:[LP],importers:[mk('A',{},l)]}],
  entryImpSelf:l=>['@use "b"; @use "sib";',{url:new URL(ent),importer:mk('E',{[B+'b']:['virt:/d/b','.b{c:d}']},l),importers:[mk('A',{sib:['virt:s','.s{a:b}']},l)],loadPaths:[FS]}],
  entryImpNested:l=>['@use "b";',{url:new URL('virt:/d/a'),importer:mk('E',{'virt:/d/b':['virt:/d/b','@use "c";'],'virt:/d/c':['virt:/d/c','.c{a:b}']},l)}],
  entryFFnested:l=>['@use "relsib"; @use "~a" as a;',{url:new URL(ent),importer:ff('E',{},l),importers:[ff('F',{'~a':B+'lp/lprel'},l)]}],
  quietEntry:l=>['@use "b"; @use "~d" as d;',{url:new URL('virt:/d/a'),quietDeps:true,WARN:1,importer:mk('E',{'virt:/d/b':['virt:/d/b','.b{c:lighten(red,1%)}']},l),importers:[mk('A',{'~d':['wirt:d','.d{c:darken(red,1%)}']},l)]}],
  quietFs:l=>['@use "~d" as d;',{url:new URL(ent),quietDeps:true,WARN:1,importers:[mk('A',{'~d':['wirt:d','.d{c:darken(red,1%)}']},l)],loadPaths:[LP]}],
  // The entry loading itself.
  loopUse:l=>['@use "entry";',{url:new URL(ent)}],
  loopImport:l=>['@import "entry";',{url:new URL(ent)}],
  loopMixed:l=>['@import "relsib";',{url:new URL(B+'_sib.scss')}],
  // Two files at one precedence tier: an error, whoever could answer next.
  ambRel:l=>['@use "amb";',{url:new URL(ent),importers:[mk('A',{amb:['virt:amb','.u{a:b}']},l)],loadPaths:[LP]}],
  ambImport:l=>['@import "amb";',{url:new URL(ent)}],
  ambLP:l=>['@use "amb";',{loadPaths:[FS,LP]}],
  ambFF:l=>['@use "~a" as a;',{importers:[ff('F',{'~a':B+'amb'},l),mk('A',{'~a':['virt:a','.u{a:b}']},l)]}],
  ffNotFile:l=>['@use "~a" as a;',{importers:[ff('F',{'~a':'virt:a'},l)]}],
  oneLetterScheme:l=>['@use "v:/d/a";',{importers:[mk('A',{'v:/d/a':['v:/d/a','@use "b";'],'v:/d/b':['v:/d/b','.b{c:d}']},l)]}],
  entryImpNoUrl:l=>['@use "b";',{importer:mk('E',{b:['virt:b','.b{c:d}']},l),importers:[mk('A',{},l)]}],
  entryImpNoUrlMap:l=>['@use "b"; @use "c";',{sourceMap:true,importer:mk('E',{b:['virt:b','.b{c:d}']},l),importers:[mk('A',{c:['virt:c','.c{c:d}']},l)]}],
  noUrl:l=>['@use "sib";',{importers:[mk('A',{},l)]}],
  importSameDirOwners:l=>['@import "~a"; @import "sib";',{url:new URL(ent),importers:[mk('A',{'~a':[B+'_a.scss','@import "sib";'],[B+'sib']:['virt:s','.u{a:b}']},l)]}],
  importTwoVirtOwners:l=>['@import "a"; @import "b";',{importers:[mk('A',{a:['virt:/d/a','@import "sib";'],'virt:/d/sib':['virt:/d/sibA','.a{x:1}']},l),mk('B',{b:['virt:/d/b','@import "sib";'],'virt:/d/sib':['virt:/d/sibB','.b{x:2}']},l)]}],
  importSameCanonTwoOwners:l=>['@import "~a"; @import "relsib_imp";',{url:new URL(ent),importers:[mk('A',{'~a':[B+'_relsib_imp.scss','@import "sib";'],[B+'sib']:['virt:s','.u{a:b}']},l)]}],
  opaqueQueryFrag:l=>['@use "virt:x/a" as z;',{importers:[mk('A',{'virt:x/a':['virt:x/a','@use "b?q=x/../y#frag/z" as q;'],'virt:x/b?q=x/../y#frag/z':['virt:x/b','.b{c:d}']},l)]}],
  opaqueDotSlash:l=>['@use "virt:x/a" as z;',{importers:[mk('A',{'virt:x/a':['virt:x/a','@use "sub/." as q; @use "sub/.." as r;'],'virt:x/sub/':['virt:x/sub/','.s{a:1}'],'virt:x/':['virt:x/','.p{a:2}']},l)]}],
  opaqueNonAscii:l=>['@use "virt:x/a" as z;',{importers:[mk('A',{'virt:x/a':['virt:x/a','@use "café b" as q;'],'virt:x/caf%C3%A9%20b':['virt:x/cafe','.c{a:1}']},l)]}],
  importReplayOwner:l=>['$pass: 1; @import "~a"; @import "replay_a"; $pass: 2; @import "~a";',{url:new URL(ent),importers:[mk('A',{'~a':[B+'_replay_a.scss','@use "sass:meta"; @if $pass == 2 { @include meta.load-css("sib2"); } .va{p:$pass}'],[B+'sib2']:['virt:s2','.sib2{from:virt}']},l)]}],
  opaqueDotDotMulti:l=>['@use "virt:x/a" as z;',{importers:[mk('A',{'virt:x/a':['virt:x/a','@use "../b/c" as q;'],'virt:/b/c':['virt:/b/c','.bc{x:1}']},l)]}],
  entryImpNonCanon:l=>{const e=mk('E',{'pkg:a/b':['canon:b','.b{x:1}']},l);e.nonCanonicalScheme='pkg';return['@use "b" as z;',{url:new URL('pkg:a/index'),importer:e}];},
  opaqueEmptySeg:l=>['@use "virt:x//a" as z;',{importers:[mk('A',{'virt:x//a':['virt:x//a','@use "../b" as q;'],'virt:x/b':['virt:x/b','.b{x:1}']},l)]}],
  importAbsCache:l=>['@import "virt:a"; @import "virt:a";',{url:new URL(ent),importers:[mk('A',{'virt:a':['virt:a','.a{x:1}']},l)]}],
  nonCanonSelf:l=>{const a=mk('A',{'virt:a':['virt:a','.a{x:1}']},l);a.nonCanonicalScheme='virt';return['@use "virt:a" as z;',{importers:[a]}];},
});

/** Run every case through `api`, sync and async. */
async function observe(api) {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "sasso-order-")));
  try {
    mkdirSync(join(dir, "lp"));
    mkdirSync(join(dir, "sub"));
    for (const [name, text] of Object.entries(FILES)) writeFileSync(join(dir, name), text + "\n");
    const B = pathToFileURL(dir).href + "/";
    const short = (s) => String(s).replaceAll(B, "FS/");
    const cases = makeCases(makeImporters(short), B, B + "entry.scss", dir, join(dir, "lp"));
    const seen = {};
    for (const [name, make] of Object.entries(cases)) {
      const runs = [];
      for (const suffix of ["", "Async"]) {
        const log = [];
        const [source, { WARN, ...options }] = make(log);
        options.logger = { warn: (m) => WARN && log.push("W " + m.split("\n")[0]), debug() {} };
        let result;
        try {
          const r =
            source === "PATH"
              ? await api["compile" + suffix](join(dir, "entry.scss"), options)
              : await api["compileString" + suffix](source, options);
          result = `${r.css.replace(/\s+/g, "")} L:${r.loadedUrls.map(short)}`;
        } catch (e) {
          const msg = String(e.sassMessage ?? e.message);
          const lines = msg.split("\n");
          if (lines[0] === "It's not clear which file to import. Found:") {
            const cands = lines.slice(1).map((l) => l.trim().split(/[\\/]/).at(-1));
            result = `ERR ${lines[0]} [${cands.join(",")}]`;
          } else {
            result = "ERR " + lines[0].replace(/^Importer Instance of '[^']+' canonicalized /, "Importer canonicalized ");
          }
        }
        runs.push([result, ...log]);
      }
      assert.deepEqual(runs[1], runs[0], `importer order: ${name}: async equals sync`);
      seen[name] = runs[0];
    }
    return seen;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

export async function checkImporterOrder(engine, api) {
  const golden = JSON.parse(readFileSync(GOLDEN, "utf8"));
  const seen = await observe(api);
  assert.deepEqual(Object.keys(seen), Object.keys(golden), "importer order: the golden covers every case");
  for (const [name, got] of Object.entries(seen)) {
    assert.deepEqual(got, golden[name], `importer order (${engine}): ${name}`);
  }
  console.log(`ok: importer order (${engine}) — ${Object.keys(golden).length} cases match dart-sass`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const sass = await import(pathToFileURL(resolve(process.argv[2])).href);
  console.log(sass.info.split("\n")[0]);
  writeFileSync(GOLDEN, JSON.stringify(await observe(sass), null, 2) + "\n");
}
