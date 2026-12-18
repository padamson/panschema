//! Load-time resolution of LinkML `imports:` into one merged schema.
//!
//! A LinkML `SchemaDefinition` may list other schemas in `imports:`.
//! Those entries deserialize today but nothing follows them, so a
//! vocabulary split across files renders only the root file's elements.
//! This module closes that gap: before any writer runs, it loads each
//! imported local file via a [`ReaderLookup`], merges its elements
//! into the root, and hands every writer a schema shaped exactly like a
//! single-file one.
//!
//! Imports resolve transitively (imports of imports), and a file
//! reached via two paths — a diamond — is loaded and merged exactly
//! once, deduplicated by canonical path.
//!
//! The merge unions `classes`, `slots`, `enums`, `types`, and
//! `prefixes`. When two files define the same name, structurally equal
//! definitions are silently unified. A differing definition is an
//! incompatible collision resolved by who wins: when the root (importing)
//! schema is one side, root precedence is deterministic, so it wins with a
//! warning; when both sides are imports (neither is the root), the survivor
//! would depend on merge order — never safe for a data-model contract — so
//! the load fails naming both files. Each merged element's origin file is
//! recorded for provenance.
//!
//! A self-import or an import cycle is a hard error, never an infinite
//! loop: every file is canonicalized and tracked on the resolution
//! path, and re-entering a path on that path is rejected — across the
//! full transitive graph, not just direct self-imports.
//!
//! Built-in and remote imports are recognized and skipped as no-ops:
//! the standard `linkml:*` modules, and any CURIE or URL that expands to
//! a remote `http(s)` URI, name well-known schemas a writer already
//! understands rather than local files to merge.
//!
//! An entry may also name a manifest `[schemas]` dependency (see
//! [`load_schema_with_deps`]): when it isn't a local file but matches a
//! declared dependency, it resolves to that dependency's schema in its own
//! package tree and merges across the package boundary. Resolution
//! precedence is local file → manifest dependency → built-in/remote, so a
//! real local import is never shadowed by a same-named dependency. Local
//! imports stay contained within their package's directory; a
//! manifest-declared dependency is a trusted jump into another tree. A
//! bare name or relative path that names no local file, no dependency, and
//! no built-in is reported through [`ImportError`] rather than crashing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::findings::{Finding, kind};
use crate::io::{IoError, ReaderLookup};
use crate::linkml::SchemaDefinition;

/// The single load path — read the input, then fold in any local `imports:` —
/// shared by every command (`generate`, `serve`, `publish`), so all three
/// render the same merged schema. A schema split across files previously
/// rendered its imports only under `generate`; `serve` and `publish` read the
/// root file alone.
///
/// A collision the root wins is returned as a warning on the
/// [`LoadedSchema`]; a collision between two imports (no principled winner)
/// fails with an [`IoError::Parse`].
/// Import-resolution failures — a missing file, a cycle, a path escaping the
/// schema directory — also surface as an [`IoError::Parse`].
pub fn load_schema(input: &Path, registry: &dyn ReaderLookup) -> Result<LoadedSchema, LoadFailure> {
    load_schema_with_deps(input, registry, &BTreeMap::new())
}

/// A loaded schema and the warnings its load raised, in the order a
/// command reports them: what the readers dropped (the root's first, then
/// each import's, prefixed by its path), which import collisions the root
/// won, then the schema-level load diagnostics. The library returns them;
/// whoever called decides how to surface them.
#[derive(Debug)]
pub struct LoadedSchema {
    pub schema: SchemaDefinition,
    pub warnings: Vec<LoadWarning>,
}

/// A warning a load raised, and the file it came from: the file a reader
/// dropped a construct from, the import whose definition the root
/// overrode, and otherwise the root schema the load began at, since a
/// diagnostic of the merged schema belongs to no one file.
/// [`crate::load_dataset`]'s warning that a dataset read no records names
/// the dataset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadWarning {
    pub file: PathBuf,
    pub kind: &'static str,
    pub message: String,
}

impl LoadWarning {
    pub fn new(file: impl Into<PathBuf>, kind: &'static str, message: impl Into<String>) -> Self {
        LoadWarning {
            file: file.into(),
            kind,
            message: message.into(),
        }
    }

    /// Whether `--strict` refuses a schema that raises this warning.
    pub fn refused_under_strict(&self) -> bool {
        crate::diagnostics::refused_under_strict(self.kind)
    }
}

impl Finding for LoadWarning {
    fn kind(&self) -> &'static str {
        self.kind
    }
    fn place(&self) -> Option<&str> {
        None
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

impl std::fmt::Display for LoadWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// A load that failed after raising warnings. The warnings describe what
/// was read before the failure, so a command reports them ahead of the
/// error just as it would have on success.
#[derive(Debug)]
pub struct LoadFailure {
    pub warnings: Vec<LoadWarning>,
    pub error: IoError,
}

impl std::fmt::Display for LoadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error)
    }
}

// No `source`: it would be the error `Display` already prints, so a
// consumer using anyhow or eyre would see the same line twice. The error
// itself is a public field for a caller that wants it.
impl std::error::Error for LoadFailure {}

impl From<IoError> for LoadFailure {
    fn from(error: IoError) -> Self {
        LoadFailure {
            warnings: Vec::new(),
            error,
        }
    }
}

/// [`load_schema`] for a version already released, such as a tag being
/// republished. A rule added since the release reports the schema rather
/// than refusing it, and the schema resolves as panschema read it when the
/// version shipped: a slot made both `identifier` and `key` keeps the flag
/// its `slot_usage` set. A released version cannot be edited, so refusing
/// it would leave nothing to publish.
pub fn load_released_schema(
    input: &Path,
    registry: &dyn ReaderLookup,
) -> Result<LoadedSchema, LoadFailure> {
    load_with(input, registry, &BTreeMap::new(), Rules::AsReleased).map(|(loaded, _)| loaded)
}

/// Whether a schema is held to today's rules or to the ones its release
/// shipped under. A refusal added to the load must honor it, or released
/// versions that predate the refusal stop publishing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rules {
    Current,
    AsReleased,
}

/// Like [`load_schema`], but also resolves `imports:` entries that name a
/// manifest `[schemas]` dependency. `deps` maps each declared dependency
/// name to the resolved main-schema file for that dependency (in its own
/// package, typically the source cache). An `imports:` entry that isn't a
/// local file and matches a `deps` key is loaded from across the package
/// boundary and merged — this is how a layering app composes fetched
/// schemas. Callers with no manifest context pass an empty map (then this
/// behaves exactly like [`load_schema`]).
pub fn load_schema_with_deps(
    input: &Path,
    registry: &dyn ReaderLookup,
    deps: &BTreeMap<String, PathBuf>,
) -> Result<LoadedSchema, LoadFailure> {
    load_schema_with_report(input, registry, deps).map(|(loaded, _)| loaded)
}

/// [`load_schema_with_deps`], with the report of which files the imports
/// resolved to and in what precedence, for a caller that reads the files
/// themselves, such as [`crate::merged_schema::merged_schema_document`].
pub fn load_schema_with_report(
    input: &Path,
    registry: &dyn ReaderLookup,
    deps: &BTreeMap<String, PathBuf>,
) -> Result<(LoadedSchema, ImportReport), LoadFailure> {
    load_with(input, registry, deps, Rules::Current)
}

fn load_with(
    input: &Path,
    registry: &dyn ReaderLookup,
    deps: &BTreeMap<String, PathBuf>,
    rules: Rules,
) -> Result<(LoadedSchema, ImportReport), LoadFailure> {
    let reader = registry.reader_for_path(input)?;
    let (mut schema, reader_warnings) = reader.read_with_warnings(input)?;
    // Read-time drops — constructs the IR cannot hold — surface with the
    // other load warnings rather than vanishing.
    let mut warnings: Vec<LoadWarning> = reader_warnings
        .into_iter()
        .map(|warning| LoadWarning::new(input, kind::SCHEMA_CONSTRUCT_DROPPED, warning))
        .collect();
    // Slot inheritance first — an inherited explicit range beats the
    // default — then the root's `default_range` fills its still-rangeless
    // slots, before any merging. Same pair runs in `resolve_into` for every
    // import, with the root's default standing in for the import's.
    crate::linkml_resolve::resolve_slot_inheritance(&mut schema);
    crate::linkml_resolve::materialize_default_range(&mut schema);

    let mut report = ImportReport::default();
    if !schema.imports.is_empty() {
        if let Err(e) = resolve_imports_into(&mut schema, input, registry, deps, &mut report) {
            // The files read before the failure already raised warnings;
            // they go out with the error.
            warnings.append(&mut report.warnings);
            return Err(LoadFailure {
                warnings,
                error: IoError::Parse(e.to_string()),
            });
        }
        warnings.append(&mut report.warnings);
        // Split collisions by who won. When the root (importing) schema wins,
        // the override is deterministic and author-controlled — warn and
        // proceed. When an *earlier import* won, the two definitions come
        // from imports and neither is the root, so the survivor was decided
        // by merge order — never a safe pick for a data-model contract. Fail,
        // naming both sources.
        let mut conflicts = Vec::new();
        for collision in &report.collisions {
            match collision.kept_from.as_deref() {
                None => warnings.push(LoadWarning::new(
                    &collision.dropped_from,
                    kind::SCHEMA_ROOT_OVERRIDES_IMPORT,
                    format!(
                        "{kind} `{name}` defined differently in `{dropped}` and the root \
                         schema; keeping the root's definition",
                        kind = collision.kind,
                        name = collision.name,
                        dropped = collision.dropped_from.display(),
                    ),
                )),
                Some(kept) => conflicts.push(format!(
                    "conflicting definitions of {kind} `{name}`: `{kept}` and `{dropped}` define \
                     it differently and neither is the importing schema, so there is no safe \
                     merge — align the two definitions or import only one",
                    kind = collision.kind,
                    name = collision.name,
                    kept = kept.display(),
                    dropped = collision.dropped_from.display(),
                )),
            }
        }
        if !conflicts.is_empty() {
            return Err(LoadFailure {
                warnings,
                error: IoError::Parse(conflicts.join("\n")),
            });
        }
    }

    // Second inheritance pass, now that the merge has made cross-file
    // parents visible — fills only fields still unset, so filled defaults
    // and same-file inheritance keep their precedence. Then the
    // deferred default fill: a specializing slot whose parent chain gave
    // it no range takes the merged default, last — ancestors beat
    // defaults, per LinkML's derivation order.
    crate::linkml_resolve::resolve_slot_inheritance(&mut schema);
    crate::linkml_resolve::materialize_deferred_default_range(&mut schema);

    // After the merge, because the two flags can come from different files.
    let conflicts = crate::diagnostics::identifier_key_conflicts(&schema);
    if rules == Rules::AsReleased {
        warnings.extend(conflicts.iter().map(|c| {
            LoadWarning::new(
                input,
                kind::SCHEMA_IDENTIFIER_KEY_CONFLICT,
                c.released_message(),
            )
        }));
    } else if !conflicts.is_empty() {
        return Err(LoadFailure {
            warnings,
            error: IoError::Parse(
                conflicts
                    .iter()
                    .map(|c| c.message())
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        });
    }

    // Schema-level diagnostics that don't depend on the output format, so every
    // command surfaces them. `--strict` enforcement and format-specific
    // warnings stay at the `generate` site.
    warnings.extend(
        crate::diagnostics::schema_load_diagnostics(&schema)
            .into_iter()
            .map(|warning| LoadWarning::new(input, warning.kind, warning.message)),
    );

    Ok((LoadedSchema { schema, warnings }, report))
}

/// Extensions tried, in order, when an `imports:` entry has no
/// extension of its own (`imports: [common]` → `common.yaml`, then
/// `.yml`, then `.ttl`).
const IMPORT_EXTENSIONS: &[&str] = &["yaml", "yml", "ttl"];

/// Errors raised while resolving `imports:`.
#[derive(Error, Debug)]
pub enum ImportError {
    /// An import entry resolved to nothing: not a local file, not a
    /// declared `[schemas]` dependency, not a built-in module. Carries the
    /// raw entry and the importing file, and points at the package
    /// workflow so a misspelled or undeclared dependency is actionable
    /// rather than a bare "no file" message.
    #[error(
        "import `{entry}` (from `{importer}`) could not be resolved: it names no local file, \
         no declared `[schemas]` dependency, and no built-in module. If it is a package \
         dependency, add it to `[schemas]` and run `panschema fetch`."
    )]
    Unresolvable { entry: String, importer: PathBuf },

    /// A self-import or an import cycle was detected. `path` is the
    /// file re-entered while already on the resolution stack.
    #[error("import cycle detected at `{}`", path.display())]
    Cycle { path: PathBuf },

    /// Reading or parsing an imported file failed.
    #[error("failed to load import `{}`: {source}", path.display())]
    Load {
        path: PathBuf,
        source: crate::io::IoError,
    },

    /// An import resolved to a path outside the root schema's own
    /// directory tree (e.g. `../../../etc/passwd`). Rejected so a schema
    /// — especially a fetched, untrusted one — can't pull arbitrary host
    /// files into the merged output.
    #[error("import `{entry}` resolves to `{}`, outside the schema directory `{}`", resolved.display(), root.display())]
    EscapesRoot {
        entry: String,
        resolved: PathBuf,
        root: PathBuf,
    },
}

/// One incompatible name collision: two files defined the same element
/// (same `kind` + `name`) with *different* definitions. The kept
/// definition wins (root precedence); the dropped one is discarded.
/// Byte-identical re-definitions never produce a `Collision` — they are
/// silently unified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collision {
    /// Element kind, e.g. `"class"`, `"slot"`, `"enum"`, `"type"`,
    /// `"prefix"`.
    pub kind: String,
    /// Element name (or prefix string) shared by both definitions.
    pub name: String,
    /// File whose definition was kept. `None` when the kept definition
    /// is a root-schema original with no recorded import origin.
    pub kept_from: Option<PathBuf>,
    /// File whose (differing) definition was dropped.
    pub dropped_from: PathBuf,
}

/// Result of a successful import resolution: which elements collided
/// incompatibly across files, and where every merged element
/// originated.
#[derive(Debug, Default)]
pub struct ImportReport {
    /// Incompatible name collisions — the kept definition won (root
    /// precedence), the differing import was discarded. Identical
    /// re-definitions are unified and produce no entry here.
    pub collisions: Vec<Collision>,
    /// For each merged element, the file it came from. Keyed by
    /// `"<kind> <name>"` so the same name across kinds stays distinct.
    pub origins: BTreeMap<String, PathBuf>,
    /// Canonical path of every import file read and merged, in the order
    /// its definitions take precedence in the merge: an importer's own
    /// before its imports', and an earlier import, with everything it
    /// imports, before a later one. A diamond-deduplicated file appears
    /// exactly once here even though two importers reference it.
    pub loaded_files: Vec<PathBuf>,
    /// The built-in and remote entries left as imports (`linkml:types`, a
    /// remote URL), each once, in the order first met. A remote CURIE is
    /// expanded through the prefixes of the file that imports it.
    pub builtin_imports: Vec<String>,
    /// What each imported file's reader dropped, each message prefixed by
    /// the file's path, in resolution order.
    pub warnings: Vec<LoadWarning>,
}

/// Resolve `root.imports` in place: load each imported local file and
/// merge its elements into `root`. `root_path` is the file the root
/// schema was read from — imports resolve relative to its directory,
/// and the root sits on the cycle-detection stack so an import that
/// points back at it (directly or transitively) is a cycle.
///
/// On return, `root` carries the union of every successfully imported
/// schema's `classes`, `slots`, `enums`, `types`, and `prefixes`, with
/// the root's own definitions taking precedence on any name collision.
/// The returned [`ImportReport`] records collisions and per-element
/// origins.
///
/// Errors on an unresolvable entry or an import cycle.
pub fn resolve_imports(
    root: &mut SchemaDefinition,
    root_path: &Path,
    registry: &dyn ReaderLookup,
    deps: &BTreeMap<String, PathBuf>,
) -> Result<ImportReport, ImportError> {
    let mut report = ImportReport::default();
    resolve_imports_into(root, root_path, registry, deps, &mut report)?;
    Ok(report)
}

/// [`resolve_imports`] writing into a caller's report, so what was read
/// before a failure — and the warnings it raised — survives the error.
fn resolve_imports_into(
    root: &mut SchemaDefinition,
    root_path: &Path,
    registry: &dyn ReaderLookup,
    deps: &BTreeMap<String, PathBuf>,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let base_dir = root_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    // The root file sits on the resolution stack so an import that
    // points back at it (directly or transitively) is a cycle. It also
    // counts as already loaded so an import pointing at the root is a
    // dedup skip on any path that isn't itself a cycle.
    let root_canonical = canonicalize_lossy(root_path);
    let mut visiting = vec![root_canonical.clone()];
    let mut loaded = std::collections::BTreeSet::from([root_canonical]);
    // The containment boundary for every import (transitively): nothing
    // may resolve outside the root schema's own directory tree. Imports
    // may descend into subdirectories and step between them, but may not
    // escape above this root — so a fetched, untrusted schema can't reach
    // arbitrary host files. Canonicalized so the `starts_with` check
    // compares real paths, not `..`-laden ones.
    let root_dir = canonicalize_lossy(&base_dir);
    let root_defaults = RootDefaults {
        namespace: crate::linkml_resolve::default_namespace(root).map(str::to_string),
        default_range: root.default_range.clone(),
    };
    resolve_into(
        root,
        &root_defaults,
        &base_dir,
        &root_dir,
        registry,
        deps,
        report,
        &mut visiting,
        &mut loaded,
    )?;
    Ok(())
}

/// What every import is normalized against, as the root file declares it:
/// the namespace its elements' default IRIs are pinned against, and the
/// `default_range` its rangeless slots take.
struct RootDefaults {
    namespace: Option<String>,
    default_range: Option<String>,
}

/// Recursive worker. Loads and merges each entry of `schema.imports`
/// into `root`, following imports of imports.
///
/// Two canonical-path sets guard the walk, and they answer different
/// questions:
///
/// - `visiting` is the *current* resolution path (a stack). A canonical
///   path already on it means an import points back at a file we're
///   still resolving — a cycle, which errors.
/// - `loaded` is every file already merged on *any* path. A canonical
///   path in it (but not on `visiting`) is a diamond: the file was
///   reached via another route and already folded in, so it is skipped
///   — not re-read, not re-merged — and its elements appear once.
///
/// Order at each entry: cycle check first (`visiting`), then dedup skip
/// (`loaded`), else record in `loaded_files` + read + recurse + merge +
/// mark as loaded. Recording before the recursion puts an importer ahead
/// of its own imports, the precedence the merge gives their definitions.
#[allow(clippy::too_many_arguments)]
fn resolve_into(
    root: &mut SchemaDefinition,
    root_defaults: &RootDefaults,
    base_dir: &Path,
    root_dir: &Path,
    registry: &dyn ReaderLookup,
    deps: &BTreeMap<String, PathBuf>,
    report: &mut ImportReport,
    visiting: &mut Vec<PathBuf>,
    loaded: &mut std::collections::BTreeSet<PathBuf>,
) -> Result<(), ImportError> {
    // Take the import list so we can mutate `root` while iterating; the
    // merged schema's `imports` is cleared (every entry is now folded
    // in, so writers see a self-contained schema). The declaring
    // schema's own prefixes classify each entry, so snapshot them before
    // merging — which unions imported prefixes into `root` — can change
    // the map mid-loop.
    let imports = std::mem::take(&mut root.imports);
    let prefixes = root.prefixes.clone();

    for entry in imports {
        // Resolve the entry to a file plus the containment root for its own
        // (transitive) local imports, in precedence order:
        //   local file → manifest dependency → built-in/remote → error.
        // Local wins so a real local import is never shadowed by a
        // same-named dependency.
        let (resolved, child_root_dir) = if let Some(local) = resolve_entry_path(&entry, base_dir) {
            // Local import: must live within the current package's tree.
            // Checked on the canonical path so `../` escapes are seen for
            // what they resolve to, not their textual form. Its own imports
            // stay contained to the same package (`root_dir` unchanged).
            let canonical = canonicalize_lossy(&local);
            if !canonical.starts_with(root_dir) {
                return Err(ImportError::EscapesRoot {
                    entry: entry.clone(),
                    resolved: canonical,
                    root: root_dir.to_path_buf(),
                });
            }
            (local, root_dir.to_path_buf())
        } else if let Some(dep_path) = deps.get(&entry) {
            // Manifest dependency: a trusted, manifest-declared jump into
            // another package tree (typically the source cache), so it is
            // *not* bound by the current package's containment root. That
            // package's own local imports are then contained to its tree.
            let dep_dir = dep_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            (dep_path.clone(), canonicalize_lossy(&dep_dir))
        } else if is_builtin_import(&entry, &prefixes) {
            // Built-in / remote imports are not local files: the standard
            // `linkml:` modules and any CURIE or URL that expands to a
            // remote URI name well-known schemas a writer already
            // understands. Skip them as no-ops.
            let entry = builtin_import_iri(&entry, &prefixes);
            if !report.builtin_imports.contains(&entry) {
                report.builtin_imports.push(entry);
            }
            continue;
        } else {
            return Err(ImportError::Unresolvable {
                entry: entry.clone(),
                importer: base_dir.to_path_buf(),
            });
        };

        let canonical = canonicalize_lossy(&resolved);
        if visiting.contains(&canonical) {
            return Err(ImportError::Cycle { path: canonical });
        }
        // Diamond dedup: a file reached via two paths is merged once.
        // Already loaded (and not on the current path) means another
        // route folded it in, so skip it without re-reading or
        // re-merging.
        if loaded.contains(&canonical) {
            continue;
        }
        report.loaded_files.push(canonical.clone());

        let reader = registry
            .reader_for_path(&resolved)
            .map_err(|source| ImportError::Load {
                path: resolved.clone(),
                source,
            })?;
        let (mut imported, reader_warnings) =
            reader
                .read_with_warnings(&resolved)
                .map_err(|source| ImportError::Load {
                    path: resolved.clone(),
                    source,
                })?;
        report
            .warnings
            .extend(reader_warnings.iter().map(|warning| {
                LoadWarning::new(
                    &resolved,
                    kind::SCHEMA_CONSTRUCT_DROPPED,
                    format!("{}: {warning}", resolved.display()),
                )
            }));
        // LinkML types a rangeless slot from the root's `default_range`
        // wherever it is declared. A Turtle file declares no default and
        // keeps its properties untyped.
        if imported.default_range.is_some() {
            imported
                .default_range
                .clone_from(&root_defaults.default_range);
        }
        crate::linkml_resolve::pin_default_uris(&mut imported, root_defaults.namespace.as_deref());
        crate::linkml_resolve::resolve_slot_inheritance(&mut imported);
        crate::linkml_resolve::materialize_default_range(&mut imported);

        // Recurse into the imported file's own imports first, resolving
        // them relative to *its* directory, before folding the imported
        // schema into the root.
        let imported_dir = resolved
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| base_dir.to_path_buf());
        visiting.push(canonical.clone());
        resolve_into(
            &mut imported,
            root_defaults,
            &imported_dir,
            &child_root_dir,
            registry,
            deps,
            report,
            visiting,
            loaded,
        )?;
        visiting.pop();

        merge_schema(root, &imported, &resolved, report);
        loaded.insert(canonical);
    }

    Ok(())
}

/// Resolve one `imports:` entry to a readable local file path.
///
/// Accepts a bare name (`common`) or a relative path (`shared/common`).
/// When the entry already carries an extension that resolves to a file,
/// it is used as-is; otherwise each candidate in [`IMPORT_EXTENSIONS`]
/// is tried in turn. Returns `None` when nothing on disk matches —
/// which the caller reports rather than crashing.
fn resolve_entry_path(entry: &str, base_dir: &Path) -> Option<PathBuf> {
    let candidate = base_dir.join(entry);
    if candidate.is_file() {
        return Some(candidate);
    }
    for ext in IMPORT_EXTENSIONS {
        let with_ext = base_dir.join(format!("{entry}.{ext}"));
        if with_ext.is_file() {
            return Some(with_ext);
        }
    }
    None
}

/// The built-in `linkml:` prefix always denotes well-known LinkML
/// modules (`types`, `units`, `mappings`, `extended_*`), whether or not
/// the schema declares the prefix explicitly.
const LINKML_PREFIX: &str = "linkml";

/// True when an `imports:` entry names a built-in / remote schema rather
/// than a local file, so local-file resolution must be skipped.
///
/// An entry qualifies when it is a bare remote URL, or a CURIE
/// `prefix:local` whose prefix is the built-in `linkml` namespace or
/// expands — via the declaring schema's own `prefixes` — to a remote
/// `http(s)` URI. Bare names and relative paths carry no such prefix and
/// fall through to local resolution.
fn is_builtin_import(entry: &str, prefixes: &BTreeMap<String, String>) -> bool {
    // A bare URL imported directly (e.g. `https://w3id.org/linkml/types`).
    if is_remote_uri(entry) {
        return true;
    }
    // CURIE form `prefix:local`. No colon → bare name / relative path,
    // which is a local import.
    let Some((prefix, _local)) = entry.split_once(':') else {
        return false;
    };
    // The standard LinkML modules are built-ins even when the schema
    // omits the prefix declaration.
    if prefix == LINKML_PREFIX {
        return true;
    }
    // Any other CURIE counts as remote only when its prefix is declared
    // and expands to a remote URI; otherwise treat it as a local path so
    // a genuine local import is never silently skipped.
    prefixes.get(prefix).is_some_and(|base| is_remote_uri(base))
}

/// A built-in or remote import as a file outside its importer can name it:
/// a `linkml:` module stays a CURIE, which every LinkML reader knows, and
/// any other CURIE expands through the importer's own prefixes.
fn builtin_import_iri(entry: &str, prefixes: &BTreeMap<String, String>) -> String {
    match entry.split_once(':') {
        Some((prefix, local)) if prefix != LINKML_PREFIX => match prefixes.get(prefix) {
            Some(base) => format!("{base}{local}"),
            None => entry.to_string(),
        },
        _ => entry.to_string(),
    }
}

/// True for an `http`/`https` URI — the shape a remote schema namespace
/// takes. Local paths and bare names are never remote.
fn is_remote_uri(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

/// Canonicalize a path for cycle tracking, falling back to the path
/// itself when it can't be canonicalized (e.g. doesn't exist yet) so a
/// missing file surfaces as `Unresolvable`/`Load` rather than a panic.
fn canonicalize_lossy(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Merge `imported` into `root`. For each of `classes`, `slots`,
/// `enums`, `types`, and `prefixes`:
///
/// - A name unused in `root` is inserted and its origin recorded.
/// - A name already present whose *existing* and *incoming* definitions
///   are structurally equal is silently unified — root keeps its copy,
///   no collision recorded (the two files simply agree).
/// - A name already present whose definitions *differ* is an
///   incompatible collision: root keeps its copy (precedence) and a
///   [`Collision`] is recorded naming the file kept (looked up from
///   `report.origins`; `None` for a root original) and the file
///   dropped (`origin`).
fn merge_schema(
    root: &mut SchemaDefinition,
    imported: &SchemaDefinition,
    origin: &Path,
    report: &mut ImportReport,
) {
    /// Merge one named map. On a name clash, compare definitions: equal
    /// → unify silently; differ → keep root's and record a collision.
    /// `kind` labels the element for the report and origin keys.
    macro_rules! merge_map {
        ($field:ident, $kind:literal) => {
            merge_map!($field, $kind, |existing, def| existing == def)
        };
        ($field:ident, $kind:literal, $same:expr) => {
            for (name, def) in &imported.$field {
                if let Some(existing) = root.$field.get(name) {
                    if !$same(existing, def) {
                        let key = format!("{} {name}", $kind);
                        report.collisions.push(Collision {
                            kind: $kind.to_string(),
                            name: name.clone(),
                            kept_from: report.origins.get(&key).cloned(),
                            dropped_from: origin.to_path_buf(),
                        });
                    }
                } else {
                    root.$field.insert(name.clone(), def.clone());
                    report
                        .origins
                        .insert(format!("{} {name}", $kind), origin.to_path_buf());
                }
            }
        };
    }

    merge_map!(
        classes,
        "class",
        crate::linkml::ClassDefinition::declares_same
    );
    merge_map!(slots, "slot", crate::linkml::SlotDefinition::declares_same);
    merge_map!(enums, "enum");
    merge_map!(types, "type", crate::linkml::TypeDefinition::declares_same);

    // Prefixes union the same way; an identical mapping unifies, a
    // differing one keeps the root's and records a `prefix` collision.
    for (prefix, base) in &imported.prefixes {
        if let Some(existing) = root.prefixes.get(prefix) {
            if existing != base {
                let key = format!("prefix {prefix}");
                report.collisions.push(Collision {
                    kind: "prefix".to_string(),
                    name: prefix.clone(),
                    kept_from: report.origins.get(&key).cloned(),
                    dropped_from: origin.to_path_buf(),
                });
            }
        } else {
            root.prefixes.insert(prefix.clone(), base.clone());
            report
                .origins
                .insert(format!("prefix {prefix}"), origin.to_path_buf());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{IoResult, Reader};
    use crate::yaml_reader::YamlReader;

    /// Most of these tests are about what loads, not what it warns; the
    /// warnings have their own tests below.
    fn load_schema(input: &Path, registry: &dyn ReaderLookup) -> IoResult<SchemaDefinition> {
        super::load_schema(input, registry)
            .map(|loaded| loaded.schema)
            .map_err(|failure| failure.error)
    }

    /// A YAML reader that reports one dropped construct per file, the way a
    /// format reader does for what the IR cannot hold.
    struct DroppingYaml(YamlReader);

    impl Reader for DroppingYaml {
        fn read(&self, input: &Path) -> IoResult<SchemaDefinition> {
            self.0.read(input)
        }
        fn read_with_warnings(&self, input: &Path) -> IoResult<(SchemaDefinition, Vec<String>)> {
            Ok((self.0.read(input)?, vec!["dropped a construct".to_string()]))
        }
        fn supported_extensions(&self) -> &[&str] {
            self.0.supported_extensions()
        }
    }

    impl ReaderLookup for DroppingYaml {
        fn reader_for_path(&self, _path: &Path) -> IoResult<&dyn Reader> {
            Ok(self)
        }
    }

    /// A YAML reader that reads `owl.yaml` with no `default_range`, the way
    /// the OWL reader reads a Turtle file.
    struct DefaultlessOwl(YamlReader);

    impl Reader for DefaultlessOwl {
        fn read(&self, input: &Path) -> IoResult<SchemaDefinition> {
            let mut schema = self.0.read(input)?;
            if input.file_name().is_some_and(|name| name == "owl.yaml") {
                schema.default_range = None;
            }
            Ok(schema)
        }
        fn supported_extensions(&self) -> &[&str] {
            self.0.supported_extensions()
        }
    }

    impl ReaderLookup for DefaultlessOwl {
        fn reader_for_path(&self, _path: &Path) -> IoResult<&dyn Reader> {
            Ok(self)
        }
    }

    /// A file read with no `default_range` at all, as a Turtle file is, keeps
    /// its rangeless properties untyped, and a LinkML file it imports still
    /// takes the root's default.
    #[test]
    fn a_file_read_with_no_default_range_keeps_its_slots_untyped() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(
            dir.join("owl.yaml"),
            "name: owl\nid: https://example.org/owl\n\
             imports:\n  - linkml\nslots:\n  label: {}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("linkml.yaml"),
            "name: linkml\nid: https://example.org/linkml\nslots:\n  note: {}\n",
        )
        .unwrap();
        let root_path = dir.join("root.yaml");
        std::fs::write(
            &root_path,
            "name: root\nid: https://example.org/root\ndefault_range: integer\n\
             imports:\n  - owl\n",
        )
        .unwrap();

        let schema = load_schema(&root_path, &DefaultlessOwl(YamlReader::new())).expect("load");
        assert_eq!(
            (
                schema.slots["label"].range.as_deref(),
                schema.slots["note"].range.as_deref()
            ),
            (None, Some("integer"))
        );
    }

    fn write_root_and_import(dir: &Path) -> PathBuf {
        std::fs::write(
            dir.join("w.yaml"),
            "name: w\nid: https://example.org/w\nclasses:\n  Widget:\n    description: theirs\n",
        )
        .unwrap();
        let root = dir.join("root.yaml");
        std::fs::write(
            &root,
            "name: root\nid: https://example.org/root\nimports:\n  - w\nclasses:\n  Widget:\n    description: ours\n",
        )
        .unwrap();
        root
    }

    /// A load returns, in order, what the root's reader dropped, what each
    /// import's reader dropped prefixed by that file, and the collision the
    /// root won — the same lines a command prints.
    #[test]
    fn a_load_returns_its_warnings_in_report_order() {
        let tmp = tempfile::tempdir().unwrap();
        let root = write_root_and_import(tmp.path());
        let loaded = super::load_schema(&root, &DroppingYaml(YamlReader::new())).expect("load");
        let import = tmp.path().join("w.yaml");
        assert_eq!(
            loaded.warnings,
            vec![
                LoadWarning::new(
                    &root,
                    kind::SCHEMA_CONSTRUCT_DROPPED,
                    "dropped a construct".to_string()
                ),
                LoadWarning::new(
                    &import,
                    kind::SCHEMA_CONSTRUCT_DROPPED,
                    format!("{}: dropped a construct", import.display())
                ),
                LoadWarning::new(
                    &import,
                    kind::SCHEMA_ROOT_OVERRIDES_IMPORT,
                    format!(
                        "class `Widget` defined differently in `{}` and the root schema; \
                         keeping the root's definition",
                        import.display()
                    )
                ),
            ],
            "each warning names the file it came from: what a reader dropped, the file it \
             read; an override, the import whose definition was dropped"
        );
    }

    #[test]
    fn a_load_warning_reports_its_kind_and_message_and_whether_strict_refuses_it() {
        use crate::findings::Finding;
        for (warning, refused) in [
            (
                LoadWarning::new("s.yaml", kind::SCHEMA_DANGLING_REFERENCE, "range `Nowhere`"),
                true,
            ),
            (
                LoadWarning::new("s.yaml", kind::SCHEMA_MULTIPLE_TREE_ROOTS, "two roots"),
                false,
            ),
        ] {
            assert_eq!(
                (
                    warning.kind(),
                    warning.place(),
                    warning.message(),
                    warning.to_string(),
                    warning.refused_under_strict()
                ),
                (
                    warning.kind,
                    None,
                    warning.message.clone(),
                    warning.message.clone(),
                    refused
                ),
                "{warning:?}"
            );
        }
        assert_eq!(
            LoadWarning::new("s.yaml", kind::SCHEMA_DANGLING_REFERENCE, "range `Nowhere`").kind(),
            "schema/dangling-reference"
        );
    }

    /// A load that fails still returns the warnings raised before the
    /// failure, so nothing a reader dropped goes unreported.
    #[test]
    fn a_failed_load_carries_the_warnings_raised_before_it() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("w.yaml"),
            "name: w\nid: https://example.org/w\n",
        )
        .unwrap();
        let root = tmp.path().join("root.yaml");
        std::fs::write(
            &root,
            "name: root\nid: https://example.org/root\nimports:\n  - w\n  - missing\n",
        )
        .unwrap();
        let failure = super::load_schema(&root, &DroppingYaml(YamlReader::new()))
            .expect_err("the missing import fails the load");
        assert!(
            failure.error.to_string().contains("missing"),
            "the error names the import: {}",
            failure.error
        );
        let import = tmp.path().join("w.yaml");
        assert_eq!(
            failure.warnings,
            vec![
                LoadWarning::new(
                    &root,
                    kind::SCHEMA_CONSTRUCT_DROPPED,
                    "dropped a construct".to_string()
                ),
                LoadWarning::new(
                    &import,
                    kind::SCHEMA_CONSTRUCT_DROPPED,
                    format!("{}: dropped a construct", import.display())
                ),
            ],
            "the root's and the read import's warnings survive the failure"
        );
    }

    /// The imported file declares the shared slot an `identifier` and the
    /// root narrows it to a `key`, so only the merged schema shows the pair.
    #[test]
    fn a_load_refuses_a_slot_made_both_identifier_and_key_across_files() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("ids.yaml"),
            "name: ids\nid: https://example.org/ids\nslots:\n  id:\n    identifier: true\n",
        )
        .unwrap();
        let root = tmp.path().join("root.yaml");
        std::fs::write(
            &root,
            "name: root\nid: https://example.org/root\nimports:\n  - ids\nclasses:\n  \
             Scoped:\n    slots: [id]\n    slot_usage:\n      id:\n        key: true\n",
        )
        .unwrap();
        let failure =
            super::load_schema(&root, &YamlReader::new()).expect_err("the pair fails the load");
        let error = failure.error.to_string();
        assert!(
            error.contains("slot `id` in class `Scoped`"),
            "the error names the slot and the class; got: {error}"
        );
    }

    /// A released version keeps the rule it was released under: the
    /// `slot_usage` flag replaces the shared slot's, in either direction,
    /// and each pair is reported rather than refused.
    #[test]
    fn a_released_load_reports_the_pair_and_lets_the_slot_usage_flag_win() {
        for (base, narrowed, expected) in [
            ("identifier", "key", (false, true)),
            ("key", "identifier", (true, false)),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("root.yaml");
            std::fs::write(
                &root,
                format!(
                    "name: root\nid: https://example.org/root\nslots:\n  id:\n    {base}: true\n\
                     classes:\n  Shared:\n    slots: [id]\n  \
                     Narrowed:\n    slots: [id]\n    slot_usage:\n      id:\n        {narrowed}: true\n"
                ),
            )
            .unwrap();
            let loaded = super::load_released_schema(&root, &YamlReader::new())
                .unwrap_or_else(|f| panic!("{base} narrowed to {narrowed} loads as released: {f}"));
            assert!(
                loaded
                    .warnings
                    .iter()
                    .any(|w| w.kind == kind::SCHEMA_IDENTIFIER_KEY_CONFLICT
                        && w.file == root
                        && !w.refused_under_strict()
                        && w.message.contains("slot `id` in class `Narrowed`")),
                "the pair is reported; got: {:?}",
                loaded.warnings
            );
            let flags = |class: &str| {
                let id = &crate::linkml_resolve::resolve_effective_slots(
                    &loaded.schema.classes[class],
                    &loaded.schema,
                )["id"];
                (id.identifier, id.key)
            };
            assert_eq!(flags("Narrowed"), expected, "{base} narrowed to {narrowed}");
            assert_eq!(
                flags("Shared"),
                (base == "identifier", base == "key"),
                "a class that does not narrow keeps the slot's flag"
            );
        }
    }

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/imports")
    }

    /// Empty manifest-dependency map for the local-imports tests (no
    /// cross-package resolution). Cross-package resolution is covered by
    /// the integration suite's two-package fixture.
    fn no_deps() -> BTreeMap<String, PathBuf> {
        BTreeMap::new()
    }

    /// Load a fixture as the root schema via the registry, the same way
    /// `generate` does before resolving imports.
    fn read_root(name: &str) -> (SchemaDefinition, PathBuf) {
        let registry = YamlReader::new();
        let path = fixtures_dir().join(name);
        let reader = registry.reader_for_path(&path).expect("reader for fixture");
        let schema = reader.read(&path).expect("read fixture");
        (schema, path)
    }

    #[test]
    fn resolve_imports_merges_single_import() {
        // `app.yaml` imports `common.yaml`, which defines `Address`.
        // After resolution the merged root carries `Address` even
        // though the root file never declared it.
        let registry = YamlReader::new();
        let (mut root, path) = read_root("app.yaml");
        assert!(
            !root.classes.contains_key("Address"),
            "Address must originate only in the import"
        );
        let report =
            resolve_imports(&mut root, &path, &registry, &no_deps()).expect("resolve imports");

        assert!(
            root.classes.contains_key("Address"),
            "imported class should be merged into the root"
        );
        // Root's own class survives the merge.
        assert!(root.classes.contains_key("Customer"));
        // Slots, enums, and types from the import are folded in too.
        assert!(root.slots.contains_key("identifier"));
        assert!(root.enums.contains_key("Country"));
        assert!(root.types.contains_key("postal_code"));
        // Provenance points the merged class at the import file.
        assert_eq!(
            report.origins.get("class Address").map(PathBuf::as_path),
            Some(fixtures_dir().join("common.yaml").as_path())
        );
        // No collisions — the two files define disjoint names.
        assert!(report.collisions.is_empty());
        // The merged schema is self-contained: imports were folded in.
        assert!(root.imports.is_empty());
    }

    #[test]
    fn resolve_imports_rejects_traversal_escaping_the_root_directory() {
        // An import that resolves outside the root schema's own directory
        // tree — `../secret` here, `../../../etc/passwd` in the wild — must
        // be rejected, not read and merged. A fetched package must not be
        // able to pull arbitrary host files into a consumer's generate.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("secret.yaml"),
            "name: secret\nid: https://example.org/secret\nclasses:\n  Leaked:\n    name: Leaked\n    description: sensitive\n",
        )
        .unwrap();
        let pkg = tmp.path().join("pkg");
        std::fs::create_dir(&pkg).unwrap();
        let root_path = pkg.join("app.yaml");
        std::fs::write(
            &root_path,
            "name: app\nid: https://example.org/app\nimports:\n  - ../secret\nclasses:\n  App:\n    name: App\n    description: root\n",
        )
        .unwrap();

        let registry = YamlReader::new();
        let reader = registry.reader_for_path(&root_path).unwrap();
        let mut root = reader.read(&root_path).unwrap();

        let err = resolve_imports(&mut root, &root_path, &registry, &no_deps())
            .expect_err("an import escaping the root directory must be rejected");
        assert!(
            matches!(err, ImportError::EscapesRoot { .. }),
            "expected EscapesRoot; got: {err:?}"
        );
        assert!(
            !root.classes.contains_key("Leaked"),
            "the escaping file's class must never be merged"
        );
    }

    #[test]
    fn resolve_imports_detects_cycle() {
        // `cycle_a` imports `cycle_b`, which imports `cycle_a` back.
        // Resolution errors with a cycle, and crucially returns rather
        // than looping forever.
        let registry = YamlReader::new();
        let (mut root, path) = read_root("cycle_a.yaml");

        let err = resolve_imports(&mut root, &path, &registry, &no_deps())
            .expect_err("a cyclic import graph must be rejected");
        assert!(
            matches!(err, ImportError::Cycle { .. }),
            "expected a cycle error, got {err:?}"
        );
    }

    #[test]
    fn resolve_imports_root_wins_on_collision() {
        // A root that itself defines a name the import also defines
        // keeps its own definition and records the collision.
        let registry = YamlReader::new();
        let (mut root, path) = read_root("app.yaml");
        // Inject a root-side `Address` so it collides with the import's.
        let mut root_address = crate::linkml::ClassDefinition::new("Address");
        root_address.description = Some("root's own Address".into());
        root.classes.insert("Address".into(), root_address);

        let report =
            resolve_imports(&mut root, &path, &registry, &no_deps()).expect("resolve imports");

        assert_eq!(
            root.classes["Address"].description.as_deref(),
            Some("root's own Address"),
            "the root's definition must win on collision"
        );
        let collision = report
            .collisions
            .iter()
            .find(|c| c.kind == "class" && c.name == "Address")
            .expect("the collision should be recorded");
        // The root's own definition was kept: a root original has no
        // recorded import origin, so `kept_from` is None. The import's
        // file is the one dropped.
        assert_eq!(collision.kept_from, None);
        assert_eq!(
            collision.dropped_from.as_path(),
            fixtures_dir().join("common.yaml").as_path()
        );
    }

    #[test]
    fn resolve_imports_dedupes_diamond() {
        // `diamond_a` imports B and C; B and C both import D. D's
        // elements appear exactly once and D is processed exactly once —
        // a single recorded origin for `DThing`, not a duplicate.
        let registry = YamlReader::new();
        let (mut root, path) = read_root("diamond_a.yaml");

        let report =
            resolve_imports(&mut root, &path, &registry, &no_deps()).expect("resolve imports");

        // Every arm's class merged in.
        assert!(root.classes.contains_key("AThing"));
        assert!(root.classes.contains_key("BThing"));
        assert!(root.classes.contains_key("CThing"));
        assert!(root.classes.contains_key("DThing"));

        // D was loaded and merged exactly once despite being reached
        // through both arms: its canonical path appears a single time in
        // the loaded-files record (the second arm hit the dedup skip).
        let diamond_d = fixtures_dir().join("diamond_d.yaml");
        let diamond_d_canonical = diamond_d.canonicalize().expect("canonicalize diamond_d");
        let d_loads = report
            .loaded_files
            .iter()
            .filter(|p| **p == diamond_d_canonical)
            .count();
        assert_eq!(
            d_loads, 1,
            "the diamond base must be processed once, not per arm: {:?}",
            report.loaded_files
        );
        // No collision: the base is merged once, never against itself.
        assert!(
            report.collisions.is_empty(),
            "the diamond base must merge once, not collide with itself: {:?}",
            report.collisions
        );
    }

    #[test]
    fn resolve_imports_reports_differing_collision_with_both_files() {
        // `conflict_root` imports two files that each define `Widget`
        // incompatibly. The first import's definition is kept; the
        // second's is dropped. The recorded collision names both files.
        let registry = YamlReader::new();
        let (mut root, path) = read_root("conflict_root.yaml");

        let report =
            resolve_imports(&mut root, &path, &registry, &no_deps()).expect("resolve imports");

        let collision = report
            .collisions
            .iter()
            .find(|c| c.kind == "class" && c.name == "Widget")
            .expect("the incompatible Widget redefinition must be reported");
        assert_eq!(
            collision.kept_from.as_deref(),
            Some(fixtures_dir().join("conflict_one.yaml").as_path()),
            "the first import's definition is the one kept"
        );
        assert_eq!(
            collision.dropped_from.as_path(),
            fixtures_dir().join("conflict_two.yaml").as_path(),
            "the second import's differing definition is the one dropped"
        );
        // The kept definition stands in the merged schema.
        assert_eq!(
            root.classes["Widget"].description.as_deref(),
            Some("A widget as defined by conflict_one")
        );
    }

    #[test]
    fn resolve_imports_unifies_identical_redefinition() {
        // `identical_root` imports two files that define `Gadget`
        // byte-identically. The two definitions agree, so they unify
        // silently: one merged element, no collision.
        let registry = YamlReader::new();
        let (mut root, path) = read_root("identical_root.yaml");

        let report =
            resolve_imports(&mut root, &path, &registry, &no_deps()).expect("resolve imports");

        assert!(root.classes.contains_key("Gadget"));
        assert!(
            report.collisions.is_empty(),
            "identical redefinitions must not be reported as collisions: {:?}",
            report.collisions
        );
    }

    #[test]
    fn merge_schema_collides_on_differing_prefix_and_unifies_identical() {
        // The prefix map merges like the other element kinds: a prefix
        // bound to a *different* URI in the import collides (root wins);
        // a prefix bound *identically* unifies with no collision.
        let mut root = SchemaDefinition::new("root");
        root.prefixes
            .insert("ex".to_string(), "https://root.example/".to_string());
        root.prefixes
            .insert("shared".to_string(), "https://shared.example/".to_string());

        let mut imported = SchemaDefinition::new("imported");
        imported
            .prefixes
            .insert("ex".to_string(), "https://other.example/".to_string());
        imported
            .prefixes
            .insert("shared".to_string(), "https://shared.example/".to_string());

        let mut report = ImportReport::default();
        merge_schema(
            &mut root,
            &imported,
            std::path::Path::new("imported.yaml"),
            &mut report,
        );

        // Root keeps its own `ex` mapping.
        assert_eq!(root.prefixes.get("ex").unwrap(), "https://root.example/");
        // Exactly the differing `ex` collides; the identical `shared`
        // unifies silently.
        let prefix_collisions: Vec<_> = report
            .collisions
            .iter()
            .filter(|c| c.kind == "prefix")
            .collect();
        assert_eq!(
            prefix_collisions.len(),
            1,
            "only the differing prefix collides: {:?}",
            report.collisions
        );
        assert_eq!(prefix_collisions[0].name, "ex");
    }

    #[test]
    fn resolve_imports_detects_transitive_cycle() {
        // `tcycle_a` → `tcycle_b` → `tcycle_c` → `tcycle_a`. Cycle
        // detection holds across the full transitive graph, not just
        // direct self-imports: resolution errors rather than looping.
        let registry = YamlReader::new();
        let (mut root, path) = read_root("tcycle_a.yaml");

        let err = resolve_imports(&mut root, &path, &registry, &no_deps())
            .expect_err("a transitive import cycle must be rejected");
        assert!(
            matches!(err, ImportError::Cycle { .. }),
            "expected a cycle error, got {err:?}"
        );
    }

    #[test]
    fn resolve_imports_skips_builtin_linkml_import() {
        // The standard way to pull in LinkML's built-in types is
        // `imports: - linkml:types` under a `linkml:` prefix that expands
        // to a remote URI. That CURIE names a well-known module, not a
        // local file, so resolution skips it as a no-op: no error, and
        // the root's own elements survive with `imports` cleared.
        let registry = YamlReader::new();
        let mut root = SchemaDefinition::new("builtin_importer");
        root.prefixes
            .insert("linkml".into(), "https://w3id.org/linkml/".into());
        root.classes.insert(
            "Customer".into(),
            crate::linkml::ClassDefinition::new("Customer"),
        );
        root.imports = vec!["linkml:types".into()];
        let root_path = fixtures_dir().join("builtin_importer.yaml");

        let report = resolve_imports(&mut root, &root_path, &registry, &no_deps())
            .expect("a standard linkml: import must resolve as a built-in no-op");

        // The built-in import contributed nothing and was not treated as
        // a missing local file.
        assert!(report.loaded_files.is_empty());
        assert!(report.collisions.is_empty());
        // The root's own definition is untouched and imports are cleared.
        assert!(root.classes.contains_key("Customer"));
        assert!(root.imports.is_empty());
    }

    #[test]
    fn resolve_imports_skips_builtin_linkml_without_declared_prefix() {
        // The `linkml:` modules are built-ins recognized by name, not by
        // prefix expansion: a schema that imports `linkml:types` without
        // declaring the `linkml` prefix must still skip it, never fall
        // through to local-file resolution.
        let registry = YamlReader::new();
        let mut root = SchemaDefinition::new("builtin_importer");
        // Deliberately no `linkml` prefix declared.
        root.imports = vec!["linkml:types".into()];
        let root_path = fixtures_dir().join("builtin_importer.yaml");

        let report = resolve_imports(&mut root, &root_path, &registry, &no_deps())
            .expect("a linkml: import is a built-in even with no prefix declared");
        assert!(report.loaded_files.is_empty());
        assert!(root.imports.is_empty());
    }

    #[test]
    fn resolve_imports_skips_remote_url_and_remote_curie() {
        // Two non-`linkml` remote forms must skip local resolution: a
        // bare `http(s)` URL, and a CURIE whose declared prefix expands
        // to a remote URI. A prefix that does *not* expand to a remote
        // URI is left for local resolution (covered elsewhere).
        let registry = YamlReader::new();
        let mut root = SchemaDefinition::new("remote_importer");
        root.prefixes
            .insert("ex".into(), "https://example.org/".into());
        root.imports = vec![
            "https://w3id.org/linkml/types".into(),
            "ex:CoreTypes".into(),
        ];
        let root_path = fixtures_dir().join("remote_importer.yaml");

        let report = resolve_imports(&mut root, &root_path, &registry, &no_deps())
            .expect("a remote URL and a remote-expanding CURIE must both be skipped");
        assert!(report.loaded_files.is_empty());
        assert!(root.imports.is_empty());
    }

    #[test]
    fn resolve_imports_skips_builtin_alongside_local_import() {
        // A built-in CURIE and a local file in the same `imports:` list:
        // the CURIE is skipped, the local file still resolves and merges.
        // The fix must not over-skip genuine local imports.
        let registry = YamlReader::new();
        let (mut root, path) = read_root("app.yaml");
        // Prepend a standard linkml: import to the local `common` import.
        root.prefixes
            .insert("linkml".into(), "https://w3id.org/linkml/".into());
        root.imports.insert(0, "linkml:types".into());

        let report =
            resolve_imports(&mut root, &path, &registry, &no_deps()).expect("resolve imports");

        // The local import still merged its class.
        assert!(root.classes.contains_key("Address"));
        // Only the local file was loaded; the built-in CURIE was skipped.
        assert_eq!(
            report.loaded_files,
            vec![fixtures_dir().join("common.yaml").canonicalize().unwrap()]
        );
    }

    #[test]
    fn resolve_imports_errors_on_unresolvable_entry() {
        // An import naming no local file is reported, not silently
        // dropped and not a panic.
        let registry = YamlReader::new();
        let mut root = SchemaDefinition::new("orphan_importer");
        root.imports = vec!["does_not_exist".into()];
        let root_path = fixtures_dir().join("orphan_importer.yaml");

        let err = resolve_imports(&mut root, &root_path, &registry, &no_deps())
            .expect_err("an unresolvable import must error");
        assert!(matches!(err, ImportError::Unresolvable { .. }));
    }

    /// Minimal single-class schema body for a temp package.
    fn schema_yaml(name: &str, class: &str) -> String {
        format!(
            "name: {name}\nid: https://example.org/{name}\ndefault_range: string\n\
             classes:\n  {class}:\n    attributes:\n      a:\n        range: string\n"
        )
    }

    #[test]
    fn resolve_imports_resolves_dependency_name_across_package_boundary() {
        // An `imports:` entry that is not a local file but names a manifest
        // dependency resolves to that dependency's schema in a *separate*
        // package tree (outside the app's own containment root) and merges.
        let registry = YamlReader::new();
        let tmp = tempfile::tempdir().expect("tempdir");
        let base_dir = tmp.path().join("base");
        let app_dir = tmp.path().join("app");
        std::fs::create_dir_all(&base_dir).expect("mkdir base");
        std::fs::create_dir_all(&app_dir).expect("mkdir app");
        let base_path = base_dir.join("base.yaml");
        std::fs::write(&base_path, schema_yaml("base", "Widget")).expect("write base");
        let app_path = app_dir.join("app.yaml");
        std::fs::write(
            &app_path,
            "name: app\nid: https://example.org/app\ndefault_range: string\n\
             imports:\n  - base\nclasses:\n  Gadget:\n    attributes:\n      a:\n        range: string\n",
        )
        .expect("write app");

        let deps = BTreeMap::from([("base".to_string(), base_path)]);
        let mut root = registry
            .reader_for_path(&app_path)
            .unwrap()
            .read(&app_path)
            .unwrap();
        resolve_imports(&mut root, &app_path, &registry, &deps).expect("resolve cross-package");

        assert!(
            root.classes.contains_key("Widget"),
            "dependency's class must merge across the package boundary"
        );
        assert!(
            root.classes.contains_key("Gadget"),
            "app's own class must remain"
        );
    }

    #[test]
    fn local_import_wins_over_a_same_named_dependency() {
        // Precedence: a real local `common.yaml` is never shadowed by a
        // dependency that happens to share its name.
        let registry = YamlReader::new();
        let tmp = tempfile::tempdir().expect("tempdir");
        let app_dir = tmp.path().join("app");
        let other_dir = tmp.path().join("other");
        std::fs::create_dir_all(&app_dir).expect("mkdir app");
        std::fs::create_dir_all(&other_dir).expect("mkdir other");
        std::fs::write(
            app_dir.join("common.yaml"),
            schema_yaml("common", "LocalOnly"),
        )
        .expect("write local common");
        let dep_common = other_dir.join("common.yaml");
        std::fs::write(&dep_common, schema_yaml("dep_common", "DepOnly"))
            .expect("write dep common");
        let app_path = app_dir.join("app.yaml");
        std::fs::write(
            &app_path,
            "name: app\nid: https://example.org/app\ndefault_range: string\n\
             imports:\n  - common\nclasses:\n  Gadget:\n    attributes:\n      a:\n        range: string\n",
        )
        .expect("write app");

        let deps = BTreeMap::from([("common".to_string(), dep_common)]);
        let mut root = registry
            .reader_for_path(&app_path)
            .unwrap()
            .read(&app_path)
            .unwrap();
        resolve_imports(&mut root, &app_path, &registry, &deps).expect("resolve");

        assert!(
            root.classes.contains_key("LocalOnly"),
            "the local common.yaml must win"
        );
        assert!(
            !root.classes.contains_key("DepOnly"),
            "a same-named dependency must not shadow the local import"
        );
    }

    #[test]
    fn merged_dependency_prefixes_expand_cross_namespace_curies() {
        // A CURIE in the imported dependency's own namespace must expand
        // after the merge: the dependency's `prefixes` union into the root,
        // so the shared `expand_curie` resolves a cross-namespace reference.
        let registry = YamlReader::new();
        let tmp = tempfile::tempdir().expect("tempdir");
        let base_dir = tmp.path().join("base");
        let app_dir = tmp.path().join("app");
        std::fs::create_dir_all(&base_dir).expect("mkdir base");
        std::fs::create_dir_all(&app_dir).expect("mkdir app");
        let base_path = base_dir.join("base.yaml");
        std::fs::write(
            &base_path,
            "name: base\nid: https://example.org/base\ndefault_range: string\n\
             prefixes:\n  bpx: https://example.org/bpx/\n\
             classes:\n  Widget:\n    attributes:\n      a:\n        range: string\n",
        )
        .expect("write base");
        let app_path = app_dir.join("app.yaml");
        std::fs::write(
            &app_path,
            "name: app\nid: https://example.org/app\ndefault_range: string\n\
             imports:\n  - base\nclasses:\n  Gadget:\n    attributes:\n      a:\n        range: string\n",
        )
        .expect("write app");

        let deps = BTreeMap::from([("base".to_string(), base_path)]);
        let mut root = registry
            .reader_for_path(&app_path)
            .unwrap()
            .read(&app_path)
            .unwrap();
        resolve_imports(&mut root, &app_path, &registry, &deps).expect("resolve");

        assert_eq!(
            crate::linkml_resolve::expand_curie(&root, "bpx:Widget").as_deref(),
            Some("https://example.org/bpx/Widget"),
            "the dependency's prefix must expand after the cross-package merge"
        );
    }

    #[test]
    fn load_schema_errors_when_two_imports_conflict() {
        // `conflict_root` imports two files that define `Widget`
        // incompatibly; neither is the root, so there is no safe winner —
        // the load must fail naming both sources, not silently pick by order.
        let registry = YamlReader::new();
        let path = fixtures_dir().join("conflict_root.yaml");
        let err =
            load_schema(&path, &registry).expect_err("conflicting imports must fail the load");
        let msg = err.to_string();
        assert!(
            msg.contains("Widget"),
            "error must name the element; got: {msg}"
        );
        assert!(
            msg.contains("conflict_one.yaml") && msg.contains("conflict_two.yaml"),
            "error must name both conflicting sources; got: {msg}"
        );
    }

    #[test]
    fn a_slot_inherits_from_a_parent_declared_in_an_imported_file() {
        // Slot-level `is_a` inheritance resolves against the merged
        // namespace: a child whose parent lives in an imported file takes
        // the parent's range once the merge lands it.
        let registry = YamlReader::new();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(
            dir.join("base.yaml"),
            "name: base\nid: https://example.org/base\nslots:\n  anchors:\n    range: integer\n    description: base anchors\n",
        )
        .unwrap();
        let root_path = dir.join("root.yaml");
        std::fs::write(
            &root_path,
            "name: root\nid: https://example.org/root\nimports:\n  - base\nslots:\n  citations:\n    is_a: anchors\n",
        )
        .unwrap();

        let schema = load_schema(&root_path, &registry).expect("load");
        assert_eq!(
            schema.slots["citations"].range.as_deref(),
            Some("integer"),
            "the cross-file parent's range must reach the child after the merge"
        );
    }

    /// LinkML types a rangeless slot from the importing schema's
    /// `default_range`, wherever the slot is declared: `gen-owl` gives an
    /// imported slot the root's default and ignores the import's own.
    #[test]
    fn an_imported_rangeless_slot_takes_the_roots_default_range() {
        let registry = YamlReader::new();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(
            dir.join("measurements.yaml"),
            "name: measurements\nid: https://example.org/measurements\n\
             default_range: float\nslots:\n  score: {}\n\
             classes:\n  Reading:\n    attributes:\n      raw: {}\n",
        )
        .unwrap();
        let root_path = dir.join("root.yaml");
        std::fs::write(
            &root_path,
            "name: root\nid: https://example.org/root\ndefault_range: string\n\
             imports:\n  - measurements\nslots:\n  title: {}\n",
        )
        .unwrap();

        let schema = load_schema(&root_path, &registry).expect("load");
        let ranges = (
            schema.slots["title"].range.as_deref(),
            schema.slots["score"].range.as_deref(),
            schema.classes["Reading"].attributes["raw"].range.as_deref(),
        );
        assert_eq!(
            ranges,
            (Some("string"), Some("string"), Some("string")),
            "(root slot, imported slot, imported attribute) all take the root's default"
        );
    }

    /// A file that omits `default_range` defers to the root as one that
    /// declares it does: the root's declared `integer` types the import's
    /// rangeless slot, not the import's implicit `string`.
    #[test]
    fn an_import_without_a_default_range_takes_the_roots() {
        let registry = YamlReader::new();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(
            dir.join("untyped.yaml"),
            "name: untyped\nid: https://example.org/untyped\nslots:\n  note: {}\n",
        )
        .unwrap();
        let root_path = dir.join("root.yaml");
        std::fs::write(
            &root_path,
            "name: root\nid: https://example.org/root\ndefault_range: integer\n\
             imports:\n  - untyped\n",
        )
        .unwrap();

        let schema = load_schema(&root_path, &registry).expect("load");
        assert_eq!(schema.slots["note"].range.as_deref(), Some("integer"));
    }

    /// A specializing slot whose parent chain yields no range falls back to
    /// the root's default, whether its own file declares a default or not,
    /// and however deep in the import graph it sits.
    #[test]
    fn an_imported_stragglers_default_comes_from_the_root() {
        let registry = YamlReader::new();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(
            dir.join("implicit_dep.yaml"),
            "name: implicit_dep\nid: https://example.org/implicit\n\
             imports:\n  - declared_dep\nslots:\n  note: {is_a: ghost}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("declared_dep.yaml"),
            "name: declared_dep\nid: https://example.org/declared\ndefault_range: float\n\
             slots:\n  score: {is_a: ghost}\n",
        )
        .unwrap();
        let root_path = dir.join("root.yaml");
        std::fs::write(
            &root_path,
            "name: root\nid: https://example.org/root\ndefault_range: integer\n\
             imports:\n  - implicit_dep\n",
        )
        .unwrap();

        let schema = load_schema(&root_path, &registry).expect("load");
        assert_eq!(
            (
                schema.slots["note"].range.as_deref(),
                schema.slots["score"].range.as_deref()
            ),
            (Some("integer"), Some("integer")),
            "(direct import, transitive import) both take the root's default"
        );
    }

    /// A cross-file specializing slot inherits its parent's effective range,
    /// which for a rangeless parent is the root's default, the same answer
    /// linkml-runtime's induced slot gives.
    #[test]
    fn a_cross_file_parents_default_is_the_roots() {
        let registry = YamlReader::new();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(
            dir.join("lib.yaml"),
            "name: lib\nid: https://example.org/lib\ndefault_range: integer\n\
             slots:\n  p: {}\n",
        )
        .unwrap();
        let root_path = dir.join("root.yaml");
        std::fs::write(
            &root_path,
            "name: root\nid: https://example.org/root\ndefault_range: string\n\
             imports:\n  - lib\nslots:\n  c: {is_a: p}\n",
        )
        .unwrap();

        let schema = load_schema(&root_path, &registry).expect("load");
        assert_eq!(
            (
                schema.slots["p"].range.as_deref(),
                schema.slots["c"].range.as_deref()
            ),
            (Some("string"), Some("string"))
        );
    }

    /// An element an import defines without a URI keeps the IRI `gen-owl`
    /// gives it in the unmerged schema, under its own file's default prefix,
    /// however deep the import and whatever the root binds that prefix to.
    #[test]
    fn an_imported_element_keeps_its_own_files_iri() {
        use crate::linkml_resolve::{class_iri_string, enum_iri_string, slot_iri_string};
        let registry = YamlReader::new();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(
            dir.join("lib.yaml"),
            "name: lib\nid: https://example.org/lib\n\
             prefixes:\n  lib: https://example.org/lib/\n  ext: https://example.org/ext/\n\
             \x20 dcterms: http://purl.org/dc/terms/\n\
             default_prefix: lib\nimports:\n  - deep\n  - same\n\
             classes:\n  lib_thing:\n    attributes:\n      raw count: {}\n\
             \x20     maker: {slot_uri: 'dcterms:creator'}\n\
             \x20 Declared: {class_uri: 'ext:Declared'}\n\
             slots:\n  item-count: {}\n  tally_of: {slot_uri: 'https://example.org/lib/tallied'}\n\
             \x20 subject: {slot_uri: 'dcterms:subject'}\nenums:\n  color_scheme: {permissible_values: {red: {}}}\n\
             types:\n  zip_code: {typeof: string}\n  postal: {typeof: string}\n\
             \x20 region: {typeof: string}\n\
             \x20 tally: {typeof: integer, uri: xsd:nonNegativeInteger}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("deep.yaml"),
            "name: deep\nid: https://example.org/deep\n\
             prefixes:\n  deep: https://example.org/deep/\ndefault_prefix: deep\n\
             classes:\n  Deep: {}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("same.yaml"),
            "name: same\nid: https://example.org/same\n\
             prefixes:\n  m: https://example.org/main/\ndefault_prefix: m\n\
             classes:\n  Shared: {}\n",
        )
        .unwrap();
        let root_path = dir.join("root.yaml");
        std::fs::write(
            &root_path,
            "name: main\nid: https://example.org/main\n\
             prefixes:\n  main: https://example.org/main/\n  lib: https://example.org/elsewhere/\n\
             \x20 deep: https://example.org/deep/\n\
             default_prefix: main\nimports:\n  - lib\nclasses:\n  Thing: {}\n\
             types:\n  postal: {typeof: string}\n  region: {typeof: integer}\n",
        )
        .unwrap();

        let (loaded, report) =
            load_schema_with_report(&root_path, &registry, &BTreeMap::new()).expect("load");
        let schema = loaded.schema;
        assert_eq!(
            report
                .collisions
                .iter()
                .filter(|collision| collision.kind == "type")
                .map(|collision| collision.name.as_str())
                .collect::<Vec<_>>(),
            ["region"],
            "a type the root and an import declare alike is one type, whatever file mints \
             it, and one they declare differently collides: {:?}",
            report.collisions
        );
        let class = |name: &str| class_iri_string(name, &schema.classes[name], &schema);
        assert_eq!(class("lib_thing"), "https://example.org/lib/LibThing");
        assert_eq!(
            slot_iri_string(
                "raw count",
                &schema.classes["lib_thing"].attributes["raw count"],
                &schema
            ),
            "https://example.org/lib/raw_count"
        );
        assert_eq!(
            slot_iri_string("item-count", &schema.slots["item-count"], &schema),
            "https://example.org/lib/item_count"
        );
        assert_eq!(
            enum_iri_string("color_scheme", &schema),
            "https://example.org/lib/ColorScheme"
        );
        assert_eq!(
            crate::linkml_resolve::type_iri_string("zip_code", &schema.types["zip_code"], &schema),
            "https://example.org/lib/ZipCode"
        );
        assert_eq!(
            crate::linkml_resolve::type_iri_string("tally", &schema.types["tally"], &schema),
            "https://example.org/lib/Tally",
            "a type at an XSD `uri` keeps its own file's IRI too"
        );
        assert_eq!(
            (
                schema.types["zip_code"].uri.as_deref(),
                schema.types["tally"].uri.as_deref()
            ),
            (None, Some("xsd:nonNegativeInteger")),
            "a type's `uri` is its literals' datatype, so the pin leaves it alone"
        );
        let lib_thing = &schema.classes["lib_thing"].attributes;
        let foreign = |slot: &crate::linkml::SlotDefinition| {
            crate::linkml_resolve::foreign_slot_iri(&slot.name, slot, &schema)
        };
        assert_eq!(
            [
                foreign(&schema.slots["item-count"]),
                foreign(&schema.slots["tally_of"]),
                foreign(&schema.slots["subject"]),
                foreign(&lib_thing["raw count"]),
                foreign(&lib_thing["maker"]),
            ],
            [
                None,
                None,
                Some("http://purl.org/dc/terms/subject".to_string()),
                None,
                Some("http://purl.org/dc/terms/creator".to_string()),
            ],
            "an imported slot is judged against its own file's namespace, not the root's"
        );
        assert_eq!(
            (
                schema.slots["item-count"].definition_uri.as_deref(),
                lib_thing["maker"].definition_uri.as_deref()
            ),
            (
                Some("https://example.org/lib/item_count"),
                Some("https://example.org/lib/maker")
            ),
            "an imported slot's native IRI is pinned as its `definition_uri`"
        );
        assert_eq!(class("Deep"), "https://example.org/deep/Deep");
        assert_eq!(class("Declared"), "https://example.org/ext/Declared");
        assert_eq!(class("Shared"), "https://example.org/main/Shared");
        assert_eq!(class("Thing"), "https://example.org/main/Thing");
        assert_eq!(
            (
                schema.classes["lib_thing"].class_uri.as_deref(),
                schema.classes["Deep"].class_uri.as_deref()
            ),
            (
                Some("https://example.org/lib/LibThing"),
                Some("https://example.org/deep/Deep")
            ),
            "the pin is the full IRI, whatever the root binds the import's prefix to"
        );
        assert_eq!(
            (
                schema.classes["Shared"].class_uri.as_deref(),
                schema.classes["Thing"].class_uri.as_deref()
            ),
            (None, None),
            "an element already minting under the root's namespace gains no URI"
        );
    }

    #[test]
    fn two_files_declaring_a_borrowed_slot_alike_declare_one_slot() {
        let registry = YamlReader::new();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        for name in ["a", "b"] {
            std::fs::write(
                dir.join(format!("{name}.yaml")),
                format!(
                    "name: {name}\nid: https://example.org/{name}\n\
                     prefixes:\n  {name}: https://example.org/{name}/\n\
                     \x20 dcterms: http://purl.org/dc/terms/\n\
                     default_prefix: {name}\n\
                     classes:\n  Gadget:\n    class_uri: dcterms:Agent\n    attributes:\n\
                     \x20     maker: {{slot_uri: 'dcterms:creator'}}\n\
                     slots:\n  title: {{slot_uri: 'dcterms:title'}}\n\
                     \x20 rating: {{range: string}}\n"
                ),
            )
            .unwrap();
        }
        let root_path = dir.join("root.yaml");
        std::fs::write(
            &root_path,
            "name: main\nid: https://example.org/main\n\
             prefixes:\n  main: https://example.org/main/\n\
             \x20 dcterms: http://purl.org/dc/terms/\n\
             default_prefix: main\nimports:\n  - a\n  - b\n\
             slots:\n  title: {slot_uri: 'dcterms:title'}\n  rating: {range: integer}\n",
        )
        .unwrap();

        let (_, report) =
            load_schema_with_report(&root_path, &registry, &BTreeMap::new()).expect("load");
        let collided: Vec<_> = report
            .collisions
            .iter()
            .map(|c| (c.kind.as_str(), c.name.as_str()))
            .collect();
        assert_eq!(
            collided,
            vec![("slot", "rating"), ("slot", "rating")],
            "a slot or a class two files declare alike is one, whatever namespace each file \
             mints in; one they declare differently still collides"
        );
    }

    #[test]
    fn load_schema_keeps_root_definition_over_a_conflicting_import() {
        // The root schema itself defines `Widget` and imports a file that
        // defines it differently. Root precedence is deterministic, so the
        // load succeeds keeping the root's definition — a warning, not a
        // failure (unlike a conflict between two imports).
        let registry = YamlReader::new();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(
            dir.join("other.yaml"),
            "name: other\nid: https://example.org/other\ndefault_range: string\n\
             classes:\n  Widget:\n    description: from import\n    attributes:\n      a:\n        range: string\n",
        )
        .unwrap();
        let root_path = dir.join("root.yaml");
        std::fs::write(
            &root_path,
            "name: root\nid: https://example.org/root\ndefault_range: string\n\
             imports:\n  - other\nclasses:\n  Widget:\n    description: from root\n    attributes:\n      a:\n        range: string\n",
        )
        .unwrap();

        let schema = load_schema(&root_path, &registry).expect("root override must succeed");
        assert_eq!(
            schema.classes["Widget"].description.as_deref(),
            Some("from root"),
            "the root's definition must win, and the load must not fail"
        );
    }

    /// A load failure reads as the error it carries, so a caller that
    /// prints it says what went wrong rather than naming a wrapper.
    #[test]
    fn a_load_failure_reads_as_its_error() {
        let failure = LoadFailure::from(IoError::Parse("could not parse `d.yaml`".to_string()));
        assert_eq!(failure.to_string(), failure.error.to_string());
        assert!(
            failure.to_string().contains("could not parse `d.yaml`"),
            "got {failure}"
        );
    }
}
