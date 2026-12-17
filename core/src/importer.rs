//! The `Importer` trait plus the built-in filesystem importer (`FsImporter`)
//! and its dart-faithful partial / index / import-only resolver.

use std::path::{Path, PathBuf};

use crate::Syntax;

/// An opaque, importer-defined canonical identifier for a resolved stylesheet.
///
/// Two URLs that canonicalize to the same `CanonicalUrl` are the SAME loaded
/// file — it is the module-cache / dedup key. What "canonical" *means* is the
/// importer's to define; sasso only uses it as an `Eq`/`Hash` key. For
/// [`FsImporter`] it is the absolute filesystem path. The field is private so
/// constraints/normalization can be added later without an API break.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CanonicalUrl(String);

impl CanonicalUrl {
    /// Wrap an importer-chosen canonical identifier.
    pub fn new(url: impl Into<String>) -> Self {
        CanonicalUrl(url.into())
    }

    /// The underlying string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The source an [`Importer::load`] produced for a [`CanonicalUrl`] — dart-sass's
/// `ImporterResult`.
#[derive(Clone, Debug)]
pub struct ImporterResult {
    /// The stylesheet source text.
    pub contents: String,
    /// The syntax `contents` should be parsed with (SCSS / indented / plain CSS).
    pub syntax: Syntax,
    /// The URL to record for this source in generated source maps (dart-sass
    /// `ImporterResult.sourceMapUrl`); `None` falls back to the canonical URL.
    pub source_map_url: Option<String>,
}

/// A real importer failure — an I/O error, a permission error, an ambiguous
/// match, an invalid URL, … — as distinct from a plain miss. Surfaced as an
/// actionable compile [`crate::Error`], never silently treated as "not found".
#[derive(Clone, Debug)]
pub struct ImporterError {
    /// Human-readable description, used as the compile error message.
    pub message: String,
}

/// Context passed to [`Importer::canonicalize`] (dart-sass's `CanonicalizeContext`).
pub struct CanonicalizeContext<'a> {
    /// `true` when resolving an `@import` (which additionally considers
    /// import-only `*.import.{scss,sass}` files), `false` for `@use`/`@forward`.
    pub from_import: bool,
    /// The canonical URL of the stylesheet containing the rule being resolved,
    /// if any (`None` only when there is no containing file). Relative URLs
    /// resolve against it.
    pub containing_url: Option<&'a CanonicalUrl>,
}

/// Resolves `@use` / `@forward` / `@import` URLs in dart-sass's two phases.
///
/// [`canonicalize`](Importer::canonicalize) maps a (possibly relative,
/// extension-less) URL to a stable canonical identity WITHOUT loading it (the
/// result is the module-cache key); [`load`](Importer::load) then fetches that
/// identity's source. Both methods distinguish three outcomes: `Ok(Some(_))` =
/// handled; `Ok(None)` = this importer doesn't handle the URL; `Err(_)` =
/// handled but failed (a real, reportable error).
///
/// Implementing this gives the caller full control over where partials come
/// from — and, crucially, keeps all file access on the caller's side of a
/// sandbox boundary.
pub trait Importer {
    /// Map `url` to its canonical identity, or `Ok(None)` if this importer
    /// cannot resolve it. MUST NOT load the file.
    fn canonicalize(
        &self,
        url: &str,
        ctx: &CanonicalizeContext<'_>,
    ) -> Result<Option<CanonicalUrl>, ImporterError>;

    /// Load the source for a [`CanonicalUrl`] previously returned by
    /// [`canonicalize`](Importer::canonicalize); `Ok(None)` if it can no longer
    /// be found.
    fn load(&self, canonical: &CanonicalUrl) -> Result<Option<ImporterResult>, ImporterError>;
}

/// A filesystem [`Importer`] resolving Sass partials (`_name.scss`,
/// `name/_index.scss`) against a list of load paths.
///
/// Intended for CLI/standalone use; an embedder inside a sandbox should
/// supply its own [`Importer`] that routes through the sandbox's file
/// capability instead of touching the disk directly.
pub struct FsImporter {
    load_paths: Vec<PathBuf>,
    dependencies: DependencySet,
    #[cfg(any(windows, target_os = "macos"))]
    real_case_cache: RealCaseCache,
}

impl FsImporter {
    /// Create an importer that searches `load_paths` in order.
    pub fn new(load_paths: Vec<PathBuf>) -> Self {
        FsImporter {
            load_paths,
            dependencies: DependencySet::default(),
            #[cfg(any(windows, target_os = "macos"))]
            real_case_cache: RealCaseCache::default(),
        }
    }

    /// The files this importer has resolved through a load path so far (see
    /// [`DependencySet`]): a shared handle that keeps filling in as the compile
    /// proceeds, so a diagnostic handler can consult it mid-compile. The record
    /// is per compilation, not per importer: hand it to
    /// [`crate::Options::with_quiet_deps`] and each compile starts it afresh.
    pub fn dependencies(&self) -> DependencySet {
        self.dependencies.clone()
    }
}

/// The files a [`FsImporter`] resolved through a load path — dart-sass's
/// "dependencies", the stylesheets `--quiet-deps` silences compiler warnings
/// from — keyed by canonical URL (what [`crate::WarnEvent::path`] carries).
///
/// dart's rule is about how a file was RESOLVED, not where it lives: a file
/// reached through a load path is a dependency, and so is anything a
/// dependency loads relatively; a file the entry (or any non-dependency) loads
/// relatively is not, even if it happens to sit under a load-path directory.
/// Clones share one set. A file reached both ways within one compilation
/// counts as a dependency (the record is a set, not a per-load trace).
///
/// The record is per compilation: a compile that receives the set through
/// [`crate::Options::with_quiet_deps`] starts it empty and, if it was itself
/// started from inside another compile (a warn handler running a nested
/// `compile` with the same importer), hands the outer compile's record back
/// when it finishes. A set shared by CONCURRENT compiles is not meaningful.
#[derive(Clone)]
pub struct DependencySet(std::sync::Arc<std::sync::Mutex<DependencyState>>);

impl std::fmt::Debug for DependencySet {
    /// Formats through [`DependencySet::lock`] (a derived impl would lock the
    /// mutex directly, which is the one access that must not happen with the
    /// arena active).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.lock() {
            Some((_paused, st)) => f
                .debug_struct("DependencySet")
                .field("set", &st.set)
                .field("depth", &st.depth)
                .finish(),
            None => f.write_str("DependencySet(<poisoned>)"),
        }
    }
}

impl Default for DependencySet {
    /// An empty set. Allocated with the bump arena paused, like every other
    /// access (see [`DependencySet::lock`]), so a set constructed from inside
    /// a compile does not have its `Arc` reclaimed by that compile's arena
    /// reset while the set lives on. (The library pauses the arena around
    /// importer, warn-handler, and host-function callbacks as well, so this
    /// guards the type on its own terms rather than relying on that.)
    fn default() -> Self {
        let _paused = crate::arena::pause();
        DependencySet(std::sync::Arc::new(std::sync::Mutex::new(
            DependencyState::default(),
        )))
    }
}

#[derive(Default, Debug)]
struct DependencyState {
    set: std::collections::HashSet<String>,
    /// How many compiles scoped on this set are running (nested ones count).
    depth: usize,
}

impl DependencySet {
    /// Lock the state with the bump arena paused. The set outlives any one
    /// compile, so nothing it owns may live in a compile's arena — and the
    /// std `Mutex` allocates its OS mutex lazily on FIRST lock: with the CLI's
    /// `ScopedAlloc` installed, a first lock from inside a compile would put
    /// that mutex in the arena, which the compile resets on the way out, and
    /// the next lock (the error-CSS re-render, a nested compile, the drop of
    /// the importer) would touch freed memory. Every access goes through here,
    /// and the guard is returned so the caller's own allocations under it
    /// (an inserted key) stay off the arena as well.
    fn lock(&self) -> Option<(crate::arena::Paused, std::sync::MutexGuard<'_, DependencyState>)> {
        let paused = crate::arena::pause();
        let guard = self.0.lock().ok()?;
        Some((paused, guard))
    }

    /// Whether the file at `canonical` was reached through a load path.
    pub fn is_dependency(&self, canonical: &str) -> bool {
        self.lock()
            .map(|(_paused, st)| st.set.contains(canonical))
            .unwrap_or(false)
    }

    /// Forget every recorded dependency. A compile scoped on this set (see
    /// [`crate::Options::with_quiet_deps`]) does this itself when it starts;
    /// an embedder reading the set by hand should do it between compiles.
    pub fn clear(&self) {
        if let Some((_paused, mut st)) = self.lock() {
            st.set.clear();
        }
    }

    /// Record `canonical` as a dependency. [`FsImporter`] calls this from its
    /// own resolution; an embedder whose importer resolves load paths itself —
    /// the wasm bridge, whose host does every file lookup — marks each
    /// dependency here, so `quietDeps` follows dart's provenance rule rather
    /// than guessing from where a file happens to live.
    pub fn mark(&self, canonical: &str) {
        if let Some((_paused, mut st)) = self.lock() {
            st.set.insert(canonical.to_string());
        }
    }

    /// Scope the record to the compile that is starting: it begins empty, and
    /// the guard restores the enclosing compile's record when a NESTED compile
    /// ends (an outermost compile leaves its record in place, readable
    /// afterwards).
    pub(crate) fn enter_compile(&self) -> DependencyScope {
        let saved = match self.lock() {
            Some((_paused, mut st)) => {
                st.depth += 1;
                std::mem::take(&mut st.set)
            }
            None => std::collections::HashSet::new(),
        };
        DependencyScope {
            set: self.clone(),
            saved,
        }
    }
}

/// Guard from [`DependencySet::enter_compile`]; see there.
pub(crate) struct DependencyScope {
    set: DependencySet,
    saved: std::collections::HashSet<String>,
}

impl Drop for DependencyScope {
    fn drop(&mut self) {
        if let Some((_paused, mut st)) = self.set.lock() {
            st.depth = st.depth.saturating_sub(1);
            if st.depth > 0 {
                // A nested compile ends: the outer compile's record comes back.
                st.set = std::mem::take(&mut self.saved);
            }
        }
    }
}

impl Importer for FsImporter {
    fn canonicalize(
        &self,
        url: &str,
        ctx: &CanonicalizeContext<'_>,
    ) -> Result<Option<CanonicalUrl>, ImporterError> {
        // dart-sass resolves a relative URL against the containing file's
        // directory first, then the configured load paths. A `CanonicalUrl`
        // here IS the absolute fs path, so the containing dir is its parent; a
        // containing URL with no parent (a bare entry name like `input.scss`)
        // means the current directory — reproducing the old base of
        // `dirname_of(url).unwrap_or_default()` (an empty string => CWD).
        //
        // NB: this `parent()`-based dirname must stay consistent with the
        // evaluator's `dirname_of` (eval/mod.rs), which derives
        // `current_file_dir` (the `@import` cache key) from the same canonical
        // URL — both use `Path::parent` + treat an empty parent as CWD.
        let base_dir: PathBuf = match ctx.containing_url {
            Some(c) => match Path::new(c.as_str()).parent() {
                Some(par) if !par.as_os_str().is_empty() => par.to_path_buf(),
                _ => PathBuf::new(),
            },
            None => PathBuf::new(),
        };
        let bases = std::iter::once(base_dir).chain(self.load_paths.iter().cloned());
        for (i, base) in bases.enumerate() {
            // `@use`/`@forward` (`from_import == false`) never consider
            // `.import` files (those are an `@import`-only escape hatch).
            match resolve_in_base(&base, url, ctx.from_import) {
                Resolution::Found(p) => {
                    // The canonical key is the absolute, lexically normalized
                    // path with real on-disk casing on Windows and macOS
                    // (dart `io.canonicalize`), so the same file loaded via
                    // different URLs is cached once. Symlinks are NOT resolved,
                    // as in dart-sass: a file reached through two links is two
                    // modules, and a source map names the link path (a pnpm
                    // `node_modules/<pkg>` path, not its `.pnpm` target).
                    let key = self.canonicalize_path(&p);
                    // Base 0 is the containing file's directory; anything
                    // else is a load path. A file found through a load path,
                    // or relatively from a file that was, is a dependency.
                    let via_load_path = i > 0;
                    let from_dependency = ctx
                        .containing_url
                        .map(|c| self.dependencies.is_dependency(c.as_str()))
                        .unwrap_or(false);
                    if via_load_path || from_dependency {
                        self.dependencies.mark(&key);
                    }
                    return Ok(Some(CanonicalUrl::new(key)));
                }
                // An ambiguous match is an error in dart-sass; we preserve the
                // existing behavior of surfacing it as a miss (the eval layer
                // turns that into the import error) rather than an `Err`.
                Resolution::Ambiguous => return Ok(None),
                Resolution::NotFound => {}
            }
        }
        Ok(None)
    }

    fn load(&self, canonical: &CanonicalUrl) -> Result<Option<ImporterResult>, ImporterError> {
        let p = Path::new(canonical.as_str());
        match std::fs::read_to_string(p) {
            Ok(contents) => Ok(Some(ImporterResult {
                contents,
                syntax: syntax_for_path(p),
                source_map_url: None,
            })),
            // The file vanished between `canonicalize` and `load` -> a miss.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            // Any other read failure (permission, invalid UTF-8, I/O) is a real,
            // reportable error via the `ImporterError` channel, not a misleading
            // "can't find stylesheet".
            Err(e) => Err(ImporterError {
                message: format!("Cannot read {}: {e}", p.display()),
            }),
        }
    }
}

/// The syntax a resolved file should be parsed with, from its extension: a
/// `.sass` file is the indented syntax, anything else (`.scss`) is SCSS.
fn syntax_for_path(p: &Path) -> Syntax {
    match p.extension().and_then(|e| e.to_str()) {
        Some(e) if e.eq_ignore_ascii_case("sass") => Syntax::Sass,
        Some(e) if e.eq_ignore_ascii_case("css") => Syntax::Css,
        _ => Syntax::Scss,
    }
}

/// Outcome of resolving an `@import` argument within a single load path.
enum Resolution {
    /// Exactly one candidate file matched.
    Found(PathBuf),
    /// Two or more candidates matched at the same precedence tier — dart-sass
    /// treats this as an error ("It's not clear which file to import.").
    Ambiguous,
    /// No candidate matched in this base directory.
    NotFound,
}

/// Resolve `@import "path"` against `base`, following dart-sass precedence.
///
/// dart-sass tries, in strict order (each "tier" is checked together; if a
/// tier has more than one match it is ambiguous, if it has exactly one that
/// wins, otherwise fall through to the next tier):
///
/// 1. import-only, non-index: `name.import.{scss,sass}` + partials
/// 2. normal, non-index:      `name.{scss,sass}` + partials
/// 3. import-only index:      `name/index.import.{…}` + `_index.import.{…}`
/// 4. normal index:           `name/index.{…}` + `_index.{…}`
///
/// An explicit `.scss`/`.sass` extension keeps only the matching extension but
/// still honours the import-only override (`name.import.scss`).
///
/// We deliberately do **not** resolve plain `.css` files here: importing a CSS
/// file as a stylesheet is a distinct feature (with its own strict-CSS parsing
/// rules) that this build doesn't implement, and treating `foo.css` as a
/// stylesheet would mis-handle constructs that dart-sass rejects.
///
/// An import-only file whose body is only `@forward`/`@use` (the real-world
/// shape — re-exporting another module) is treated as unusable and skipped,
/// since this build has no module system; resolution then falls through to the
/// normal file, matching the output we can actually produce.
fn resolve_in_base(base: &Path, path: &str, allow_import_only: bool) -> Resolution {
    // dart-sass normalizes the URL lexically before touching the filesystem,
    // so `foo/bar/../baz` resolves even when `foo/bar` doesn't exist.
    let normalized = lexical_normalize(path);
    let path = normalized.as_str();
    let p = Path::new(path);
    let dir = match p.parent() {
        Some(par) if !par.as_os_str().is_empty() => base.join(par),
        _ => base.to_path_buf(),
    };
    let file = p.file_name().and_then(|s| s.to_str()).unwrap_or(path);

    // Explicit `.css` extension: only the plain-CSS candidate is considered.
    // (An `@import "x.css"` never reaches here — it's a passthrough upstream —
    // but `@use "x.css"` does.)
    if let Some(stem) = file.strip_suffix(".css") {
        return match tier_exact(&dir, stem, &["css"], false) {
            Tier::One(p) => Resolution::Found(p),
            Tier::Many => Resolution::Ambiguous,
            Tier::None => Resolution::NotFound,
        };
    }

    // Explicit `.scss`/`.sass` extension: only that extension is considered.
    let explicit_ext = [".scss", ".sass"].into_iter().find(|ext| file.ends_with(ext));

    if let Some(ext) = explicit_ext {
        let stem = &file[..file.len() - ext.len()];
        // Strip the leading dot so `ext` is e.g. "scss".
        let ext = &ext[1..];
        // Tier 1: import-only override for the explicit extension.
        if allow_import_only {
            match tier_exact(&dir, stem, &[ext], true) {
                Tier::One(p) => return Resolution::Found(p),
                Tier::Many => return Resolution::Ambiguous,
                Tier::None => {}
            }
        }
        // Tier 2: the file as written (+ partial).
        return match tier_exact(&dir, stem, &[ext], false) {
            Tier::One(p) => Resolution::Found(p),
            Tier::Many => Resolution::Ambiguous,
            Tier::None => Resolution::NotFound,
        };
    }

    // Extensionless: scss/sass are equal precedence, css is a fallback.
    let mut non_index: Vec<(&str, bool)> = Vec::with_capacity(2);
    if allow_import_only {
        non_index.push((file, true));
    }
    non_index.push((file, false));
    for (stem, import_only) in &non_index {
        match tier_with_extensions(&dir, stem, *import_only) {
            Tier::One(p) => return Resolution::Found(p),
            Tier::Many => return Resolution::Ambiguous,
            Tier::None => {}
        }
    }

    // A plain `.css` file (loaded in plain-CSS mode): after the Sass
    // candidates, but BEFORE index files (dart-sass `_tryPathWithExtensions`
    // tries `$path.css` before `_tryPathAsDirectory`).
    match tier_exact(&dir, file, &["css"], false) {
        Tier::One(p) => return Resolution::Found(p),
        Tier::Many => return Resolution::Ambiguous,
        Tier::None => {}
    }

    // Index files live in a subdirectory named after the import path.
    let index_dir = dir.join(file);
    let index_modes: &[bool] = if allow_import_only {
        &[true, false]
    } else {
        &[false]
    };
    for import_only in index_modes {
        match tier_with_extensions(&index_dir, "index", *import_only) {
            Tier::One(p) => return Resolution::Found(p),
            Tier::Many => return Resolution::Ambiguous,
            Tier::None => {}
        }
    }

    Resolution::NotFound
}

impl FsImporter {
    /// Compute the canonical key for a resolved path: absolute, lexically
    /// normalized, and (on Windows and macOS) resolved to its real on-disk
    /// casing without following symlinks.
    ///
    /// Matches dart-sass 1.104.1 `lib/src/io.dart` (`canonicalize` /
    /// `_realCasePath`, addressing `sass/dart-sass#1169`): Windows and macOS
    /// volumes may be case-insensitive OR case-sensitive (per-directory
    /// case-sensitivity on Windows, APFS case-sensitive on macOS), so blindly
    /// lowercasing fails when a directory is case-sensitive and skips dedup
    /// on macOS. Measured against dart-sass 1.104.1 on macOS on 2026-12-17.
    ///
    /// Intentional improvement over dart-sass: `find_unique_case_match` checks
    /// all `read_dir` entries rather than only files, so symlinked directories
    /// also resolve their real on-disk casing.
    fn canonicalize_path(&self, p: &Path) -> String {
        let normalized = lexical_absolute_normalized(p);
        #[cfg(windows)]
        let normalized = match normalized.to_str().and_then(uppercase_drive_prefix) {
            Some(up) => PathBuf::from(up),
            None => normalized,
        };
        #[cfg(any(windows, target_os = "macos"))]
        let normalized = real_case_path(&normalized, &self.real_case_cache);
        normalized.to_string_lossy().into_owned()
    }
}

/// Per-importer cache mapping normalized directory paths to their resolved
/// on-disk casing, matching dart-sass's `_realCaseCache`.
///
/// Every access pauses the bump arena for the same reason as
/// [`DependencySet::lock`]: `FsImporter` outlives individual compiles, so
/// neither the lazily-initialized OS mutex nor cached `PathBuf` entries may
/// be allocated inside a compile's bump arena.
#[cfg(any(windows, target_os = "macos", test))]
#[derive(Default)]
struct RealCaseCache(std::sync::Mutex<std::collections::HashMap<PathBuf, PathBuf>>);

#[cfg(any(windows, target_os = "macos", test))]
impl RealCaseCache {
    fn get(&self, path: &Path) -> Option<PathBuf> {
        let _paused = crate::arena::pause();
        self.0.lock().ok()?.get(path).cloned()
    }

    fn insert(&self, key: PathBuf, value: PathBuf) {
        let _paused = crate::arena::pause();
        if let Ok(mut map) = self.0.lock() {
            map.insert(key, value);
        }
    }
}

/// Uppercase a Windows drive letter prefix (`c:\...` -> `C:\...`,
/// `\\?\c:\...` -> `\\?\C:\...`, `\\.\c:\...` -> `\\.\C:\...`). Returns
/// `None` when the prefix is already uppercase or not a drive path.
#[cfg(any(windows, test))]
fn uppercase_drive_prefix(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let idx = if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
        4
    } else {
        0
    };
    let drive = *bytes.get(idx)?;
    if drive.is_ascii_lowercase() && bytes.get(idx + 1) == Some(&b':') {
        let mut out = String::with_capacity(s.len());
        out.push_str(&s[..idx]);
        out.push((drive as char).to_ascii_uppercase());
        out.push_str(&s[idx + 1..]);
        Some(out)
    } else {
        None
    }
}

/// Resolve `path` to its real on-disk casing without dereferencing symlinks.
#[cfg(any(windows, target_os = "macos", test))]
fn real_case_path(path: &Path, cache: &RealCaseCache) -> PathBuf {
    real_case_path_inner(path, None, cache, true)
}

#[cfg(any(windows, target_os = "macos", test))]
fn real_case_path_inner(
    path: &Path,
    real_hint: Option<&Path>,
    cache: &RealCaseCache,
    is_leaf: bool,
) -> PathBuf {
    let Some(parent) = path.parent() else {
        return path.to_path_buf();
    };
    if parent.as_os_str().is_empty() || parent == path {
        return path.to_path_buf();
    }
    let Some(orig_name) = path.file_name() else {
        return path.to_path_buf();
    };

    // Only cache ancestor directories, not the leaf file, so an in-place
    // rename on a reused `FsImporter` is observed fresh.
    if !is_leaf {
        if let Some(cached) = cache.get(path) {
            return cached;
        }
    }

    let is_symlink = std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);

    let resolved = if !is_symlink {
        let owned_real;
        let real_path = match real_hint {
            Some(hint) => hint,
            None => match std::fs::canonicalize(path) {
                Ok(p) => {
                    owned_real = p;
                    &owned_real
                }
                Err(_) => return path.to_path_buf(),
            },
        };
        match real_path.file_name() {
            Some(real_name) if os_str_eq_ignore_case(orig_name, real_name) => {
                let dir = real_case_path_inner(parent, real_path.parent(), cache, false);
                dir.join(real_name)
            }
            _ => {
                // Short 8.3 name (e.g. `RUNNER~1` -> `runneradmin`) or mount/subst
                // alias: keep `orig_name` and drop `real_hint` so parent recursion
                // stays aligned with `path`.
                let dir = real_case_path_inner(parent, None, cache, false);
                dir.join(orig_name)
            }
        }
    } else {
        let real_dir = real_case_path_inner(parent, None, cache, false);
        match find_unique_case_match(&real_dir, orig_name) {
            Some(matched) => real_dir.join(matched),
            None => real_dir.join(orig_name),
        }
    };

    if !is_leaf {
        cache.insert(path.to_path_buf(), resolved.clone());
    }
    resolved
}

/// Find the unique entry in `dir` matching `target` case-insensitively.
/// Returns `None` when no entry matches, `dir` cannot be read, or multiple
/// case-variants exist (a case-sensitive directory).
#[cfg(any(windows, target_os = "macos", test))]
fn find_unique_case_match(dir: &Path, target: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut matched = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if os_str_eq_ignore_case(&name, target) {
            if matched.is_some() {
                return None;
            }
            matched = Some(name);
        }
    }
    matched
}

#[cfg(any(windows, target_os = "macos", test))]
fn os_str_eq_ignore_case(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    if a == b {
        return true;
    }
    match (a.to_str(), b.to_str()) {
        (Some(sa), Some(sb)) => {
            if sa.is_ascii() && sb.is_ascii() {
                sa.eq_ignore_ascii_case(sb)
            } else {
                sa.to_lowercase() == sb.to_lowercase()
            }
        }
        _ => false,
    }
}

/// The absolute path with `.`/`..` segments removed lexically — no `realpath`,
/// so symlinks stay unresolved. A relative path is taken from the current
/// directory.
fn lexical_absolute_normalized(p: &Path) -> PathBuf {
    use std::path::Component;
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                // `/..` at the root stays at the root, like `p.normalize`.
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// Lexically remove `.` and `..` segments from a URL path (no filesystem
/// access; leading `..` segments that would escape are kept).
fn lexical_normalize(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if matches!(out.last(), Some(&s) if s != "..") {
                    out.pop();
                } else {
                    out.push("..");
                }
            }
            s => out.push(s),
        }
    }
    let mut s = out.join("/");
    if path.starts_with('/') {
        s.insert(0, '/');
    }
    if s.is_empty() {
        s.push('.');
    }
    s
}

/// One precedence tier's matches.
enum Tier {
    None,
    One(PathBuf),
    Many,
}

impl Tier {
    fn from(mut found: Vec<PathBuf>) -> Tier {
        match found.len() {
            0 => Tier::None,
            1 => Tier::One(found.pop().unwrap_or_default()),
            _ => Tier::Many,
        }
    }
}

/// Try a tier with the standard extension grouping: `scss` and `sass` are
/// checked together (any match there wins the tier). Each extension is checked
/// in both non-partial and partial (`_name`) forms.
fn tier_with_extensions(dir: &Path, stem: &str, import_only: bool) -> Tier {
    tier_exact(dir, stem, &["scss", "sass"], import_only)
}

/// Collect existing candidate files for `stem` under `dir` across `exts`, in
/// non-partial and partial forms, optionally inserting the `.import` suffix
/// (import-only files). Returns how many matched.
fn tier_exact(dir: &Path, stem: &str, exts: &[&str], import_only: bool) -> Tier {
    let mut found = Vec::new();
    let suffix = if import_only { ".import" } else { "" };
    for ext in exts {
        for name in [format!("_{stem}{suffix}.{ext}"), format!("{stem}{suffix}.{ext}")] {
            let cand = dir.join(&name);
            if cand.is_file() {
                found.push(cand);
            }
        }
    }
    Tier::from(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sasso_imp_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    #[test]
    fn uppercase_drive_prefix_normalizes_windows_drives() {
        assert_eq!(uppercase_drive_prefix(r"c:\a\b").as_deref(), Some(r"C:\a\b"));
        assert_eq!(uppercase_drive_prefix(r"C:\a\b"), None);
        assert_eq!(
            uppercase_drive_prefix(r"\\?\c:\a\b").as_deref(),
            Some(r"\\?\C:\a\b")
        );
        assert_eq!(uppercase_drive_prefix(r"\\.\d:\x").as_deref(), Some(r"\\.\D:\x"));
        assert_eq!(uppercase_drive_prefix("/a/b"), None);
        assert_eq!(uppercase_drive_prefix(r"\\server\share\a"), None);
    }

    #[test]
    fn os_str_eq_ignore_case_handles_ascii_unicode_and_aliases() {
        assert!(os_str_eq_ignore_case(
            OsStr::new("MyFile.scss"),
            OsStr::new("myfile.scss")
        ));
        assert!(os_str_eq_ignore_case(OsStr::new("ÄRGER"), OsStr::new("ärger")));
        assert!(!os_str_eq_ignore_case(
            OsStr::new("RUNNER~1"),
            OsStr::new("runneradmin")
        ));
    }

    #[test]
    fn find_unique_case_match_handles_unique_and_missing_entries() {
        let dir = scratch("unique_match");
        std::fs::write(dir.join("MyFile.scss"), "").unwrap();
        assert_eq!(
            find_unique_case_match(&dir, OsStr::new("myfile.scss")),
            Some(std::ffi::OsString::from("MyFile.scss"))
        );
        assert_eq!(find_unique_case_match(&dir, OsStr::new("missing.scss")), None);

        // On case-sensitive filesystems, creating two case-variants yields None
        // so neither spelling is overwritten.
        std::fs::write(dir.join("Dup.scss"), "").unwrap();
        std::fs::write(dir.join("dup.scss"), "").unwrap();
        let count = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| os_str_eq_ignore_case(&e.file_name(), OsStr::new("dup.scss")))
            .count();
        if count > 1 {
            assert_eq!(find_unique_case_match(&dir, OsStr::new("DUP.scss")), None);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fs_importer_preserves_on_disk_casing_and_symlinks() {
        let dir = scratch("real_case");
        let sub = dir.join("MySub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("_MyFile.scss"), ".a { color: red; }\n").unwrap();
        let entry = dir.join("entry.scss");
        std::fs::write(&entry, "").unwrap();
        let entry_canon = CanonicalUrl::new(entry.to_string_lossy().into_owned());
        let imp = FsImporter::new(Vec::new());
        let ctx = CanonicalizeContext {
            from_import: false,
            containing_url: Some(&entry_canon),
        };

        let exact = imp
            .canonicalize("MySub/MyFile", &ctx)
            .unwrap()
            .expect("exact match");
        let sep = std::path::MAIN_SEPARATOR;
        assert!(
            exact.as_str().ends_with(&format!("MySub{sep}_MyFile.scss")),
            "expected mixed case preserved, got {:?}",
            exact.as_str()
        );

        #[cfg(any(windows, target_os = "macos"))]
        if dir.join("mysub/_myfile.scss").is_file() {
            let lower = imp
                .canonicalize("mysub/myfile", &ctx)
                .unwrap()
                .expect("case-insensitive match");
            assert_eq!(lower, exact);
        }

        #[cfg(unix)]
        {
            let target_dir = dir.join("RealTargetDir");
            std::fs::create_dir_all(&target_dir).unwrap();
            std::fs::write(target_dir.join("_RealFile.scss"), ".sym { color: blue; }\n").unwrap();
            std::os::unix::fs::symlink(&target_dir, dir.join("SymDir")).unwrap();
            std::os::unix::fs::symlink(target_dir.join("_RealFile.scss"), dir.join("_SymFile.scss")).unwrap();

            let sym_dir_exact = imp
                .canonicalize("SymDir/RealFile", &ctx)
                .unwrap()
                .expect("symdir match");
            assert!(
                sym_dir_exact.as_str().ends_with("SymDir/_RealFile.scss"),
                "symlink dir should not be dereferenced, got {:?}",
                sym_dir_exact.as_str()
            );

            #[cfg(target_os = "macos")]
            if dir.join("symdir/_realfile.scss").is_file() {
                let sym_dir_lower = imp
                    .canonicalize("symdir/realfile", &ctx)
                    .unwrap()
                    .expect("case-insensitive symdir");
                assert_eq!(sym_dir_lower, sym_dir_exact);

                let sym_file_lower = imp
                    .canonicalize("symfile", &ctx)
                    .unwrap()
                    .expect("case-insensitive symfile");
                assert!(
                    sym_file_lower.as_str().ends_with("/_SymFile.scss"),
                    "expected _SymFile.scss, got {:?}",
                    sym_file_lower.as_str()
                );
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_case_path_caches_ancestors_and_keeps_symlinks() {
        let dir = scratch("real_case_cache");
        let sub = dir.join("MySub");
        std::fs::create_dir_all(&sub).unwrap();
        let file_a = sub.join("_A.scss");
        let file_b = sub.join("_B.scss");
        std::fs::write(&file_a, "").unwrap();
        std::fs::write(&file_b, "").unwrap();

        let cache = RealCaseCache::default();
        let sep = std::path::MAIN_SEPARATOR;
        let res_a = real_case_path(&file_a, &cache);
        let res_b = real_case_path(&file_b, &cache);
        assert!(
            res_a.to_string_lossy().ends_with(&format!("MySub{sep}_A.scss")),
            "unexpected res_a: {res_a:?}"
        );
        assert!(
            res_b.to_string_lossy().ends_with(&format!("MySub{sep}_B.scss")),
            "unexpected res_b: {res_b:?}"
        );

        #[cfg(unix)]
        {
            let target_dir = dir.join("RealTargetDir");
            std::fs::create_dir_all(&target_dir).unwrap();
            std::fs::write(target_dir.join("_RealFile.scss"), "").unwrap();
            std::os::unix::fs::symlink(&target_dir, dir.join("SymDir")).unwrap();

            let res_sym = real_case_path(&dir.join("SymDir/_RealFile.scss"), &cache);
            assert!(
                res_sym.to_string_lossy().ends_with("SymDir/_RealFile.scss"),
                "symlink should not be dereferenced: {res_sym:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
