// sasso/native — the dart-sass *modern* API on the NATIVE Node addon
// (no wasm, no asyncify). Same API and byte-identical output as the default
// wasm entries; each async compile runs on its own OS thread, so concurrent
// compiles scale across cores. `loadPaths`/relative resolution run natively in
// Rust; only user importers, custom functions, and the logger cross into JS.
//
// The compiled addon (`sasso.node`) resolves in order:
//   1. `SASSO_NATIVE_BINARY` — explicit path override (dev/tests);
//   2. the platform package `sasso-native-<platform>-<arch>[-<libc>]`
//      (published alongside `sasso` as an optionalDependency, so `npm install
//      sasso` fetches exactly the one matching this machine);
//   3. the repo-local build `../../napi/npm/sasso.node` (a git checkout after
//      `bash napi/build.sh`; never present in the published tarball).
// A miss throws with the supported-platform list and points at the wasm
// entries, which work everywhere. The default `sasso` entry (via the `"node"`
// export condition) probes this same binding and falls back to wasm instead of
// throwing when it is absent.
//
// Shares `_importer.mjs` (user-importer chain), `_value.mjs` (custom-function
// byte protocol over the native valueOp), and `_exception.mjs`'s Exception with
// the wasm entries — one source of truth for API semantics. Loading the addon,
// the option mapping and the result shapes are `_nativecore.mjs`'s, which the
// CLI imports without this file.

import { Exception, Logger } from "./_exception.mjs";
import { valueApi } from "./_value.mjs";
import { loadNative, _cliBatch } from "./_nativecore.mjs";
import { createNativeApi } from "./_nativeapi.mjs";

const error = loadNative();
if (error) throw error;

const api = createNativeApi();

export const {
  compile,
  compileAsync,
  compileString,
  compileStringAsync,
  initCompiler,
  initAsyncCompiler,
  configure,
  info,
} = api;

export { Exception, Logger, _cliBatch };

export {
  Value,
  SassBoolean,
  SassColor,
  SassList,
  SassArgumentList,
  SassMap,
  SassNumber,
  SassString,
  SassCalculation,
  CalculationOperation,
  SassFunction,
  SassMixin,
  sassTrue,
  sassFalse,
  sassNull,
} from "./_value.mjs";

export default {
  ...api,
  Exception,
  Logger,
  ...valueApi,
};
