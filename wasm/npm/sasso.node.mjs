// sasso — the default entry in Node (the "node" condition of the "." export).
// Uses the native addon when it loads and the size-optimized wasm build, i.e.
// what `sasso.mjs` always is, when it does not. Same API, same output.
//
// `SASSO_ENGINE=wasm|native` forces one, as it does for the CLI; a demanded
// native engine that is unavailable throws instead of falling back.
//
// Everything here is synchronous: a top-level await would make
// `require("sasso")`, which is how sass-loader configs load it, fail with
// ERR_REQUIRE_ASYNC_MODULE.
import { makeApi, info as wasmInfo } from "./_loader.mjs";
import { Exception, Logger } from "./_exception.mjs";
import { loadNative } from "./_nativecore.mjs";
import { createNativeApi } from "./_nativeapi.mjs";
import { valueApi } from "./_value.mjs";

function selectApi() {
  const want = process.env.SASSO_ENGINE;
  if (want !== "wasm") {
    const error = loadNative();
    if (!error) return createNativeApi();
    if (want === "native") throw error;
    // No addon is ordinary (musl, Windows, `--omit=optional`) and stays quiet.
    // One that was found and refused is a broken install, and falling back
    // without a word would hide it (#114).
    if (error.code === "SASSO_ADDON_VERSION_MISMATCH") {
      process.emitWarning(`${error.message} Falling back to the wasm engine, which is slower.`, {
        code: error.code,
      });
    }
  }
  const api = makeApi(
    new URL("./sasso.wasm", import.meta.url),
    new URL("./sasso.async.wasm", import.meta.url),
  );
  return { ...api, info: wasmInfo };
}

const api = selectApi();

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
export { Exception, Logger };
// The dart-sass Value type system, for custom `functions`.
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

export default { ...api, Exception, Logger, ...valueApi };
