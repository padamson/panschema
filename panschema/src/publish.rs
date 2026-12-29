//! `panschema-publish.toml` — the schema-side publishing standard.
//!
//! Schema repositories include this file at their root to declare what they
//! publish: name, version, the LinkML spec version they target, and which
//! files contain the schema. panschema reads it during `fetch` to know what
//! to pull from the repo.
//!
//! Reference: [`docs/features/05-schema-manager.md`](../../docs/features/05-schema-manager.md)

use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Standard filename for the schema-side publishing standard.
pub const PUBLISH_FILENAME: &str = "panschema-publish.toml";

/// Parse error specific to `panschema-publish.toml`.
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    #[error("failed to read publish spec: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid publish spec: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("`{}` already exists in `{}` (pass `--force` to overwrite)", PUBLISH_FILENAME, dir.display())]
    AlreadyExists { dir: PathBuf },
    #[error(
        "[[instances]] `{name}` names `{}`, which does not resolve inside the package; \
         a consumer that names the dataset refuses it, so move the data inside",
        data.display()
    )]
    DatasetOutsidePackage {
        name: String,
        /// The `data` path as the publish manifest writes it.
        data: PathBuf,
    },
    #[error("[[instances]] `{name}` names `{}`, which cannot be resolved: {message}", data.display())]
    DatasetUnreadable {
        name: String,
        /// The `data` path as the publish manifest writes it.
        data: PathBuf,
        message: String,
    },
    #[error("malformed publish spec (toml_edit): {0}")]
    Edit(#[from] toml_edit::TomlError),
    #[error("`[schema].version` is missing or not a string in the publish file")]
    MissingVersionField,
    #[error("`{value}` is not a valid semver version")]
    InvalidVersion { value: String },
    #[error("at most one `[[instances]]` entry may set `default = true`; found: {names}")]
    MultipleDefaults { names: String },

    #[error(
        "[publishing].current = `{current}` must appear in [publishing].versions = {versions:?} or equal [publishing].edge = {edge:?}"
    )]
    InvalidCurrent {
        current: String,
        versions: Vec<String>,
        edge: Option<String>,
    },
    #[error(
        "[publishing].current is left to the newest release, but {} and there is no edge; set `current` or tag a release",
        match (*derived, versions.is_empty()) {
            (true, true) => "the repository has no release tag".to_string(),
            (false, true) => "[publishing].versions is empty".to_string(),
            (_, false) => format!(
                "none of {versions:?} is a release (a pre-release, or a tag that is not semver, never stands as current)"
            ),
        }
    )]
    NoDefaultCurrent {
        versions: Vec<String>,
        derived: bool,
    },
    #[error(
        "could not list the tags of `{}` to fill in [publishing].versions: {message}",
        repo_root.display()
    )]
    TagsUnreadable { repo_root: PathBuf, message: String },
    #[error(
        "`{}` is a shallow clone, whose tags may be incomplete, so [publishing].versions cannot be read from them; fetch the whole history (`fetch-depth: 0` for actions/checkout) or list `versions`",
        repo_root.display()
    )]
    ShallowRepository { repo_root: PathBuf },
    #[error("the release list has not been read from the repository's tags")]
    ReleasesUnresolved,
    #[error(
        "`{tag}`, a tag taken from the repository, cannot publish: {source}; list [publishing].versions to leave it out"
    )]
    DerivedTag {
        tag: String,
        #[source]
        source: Box<PublishError>,
    },
    #[error(
        "the following git refs failed to resolve in `{}`: {} \
         (each name is tried as a local ref, then as the remote-tracking branch \
         `<remote>/<name>` of exactly one remote; a tag checkout needs the \
         branch fetched, and a name two remotes carry is ambiguous)",
        repo_root.display(),
        refs.join(", ")
    )]
    RefsUnresolvable {
        repo_root: PathBuf,
        refs: Vec<String>,
    },
    #[error("`git show {ref_}:{path}` failed in `{repo_root}`: {stderr}")]
    ExtractFailed {
        repo_root: String,
        ref_: String,
        path: String,
        stderr: String,
    },
    #[error("`git` not found on PATH — required for versioned publish")]
    GitNotFound,
    #[error(
        "`panschema publish` requires a [publishing] section in {}",
        PUBLISH_FILENAME
    )]
    MissingPublishingSection,
    #[error("failed to generate docs for version `{version}`: {message}")]
    GenerateFailed { version: String, message: String },
    #[error(
        "[publishing.pages.{dep}] configures a page, but no [[instances]] entry publishes to it (none has schema = \"{dep}\")"
    )]
    PageWithoutEntries { dep: String },
    #[error("could not read the repo's panschema.toml manifest: {message}")]
    ManifestUnreadable { message: String },
    #[error("[[instances]] entry `{entry}` publishes to dependency `{dep}`, but {reason}")]
    UnknownDependency {
        entry: String,
        dep: String,
        reason: String,
    },
    #[error("`{value}` cannot be used as {what}: {problem}")]
    InvalidSegment {
        what: String,
        value: String,
        problem: String,
    },
    #[error(
        "[editions] reads its release list from [publishing], which {} does not have",
        PUBLISH_FILENAME
    )]
    EditionsWithoutPublishing,
    #[error(
        "[publishing].versions entry `{version}` is not a semver version, so its book edition cannot be known"
    )]
    EditionVersionNotSemver { version: String },
    #[error("[publishing].versions lists one version twice, as `{first}` and as `{second}`")]
    DuplicateVersion { first: String, second: String },
    #[error("[editions] builds every edition from [publishing].edge, which is not set")]
    EditionsWithoutEdge,
    #[error(
        "[editions] declares no edition; add an [[editions.edition]] with `id`, `book` and `from` for each book"
    )]
    NoEditionDeclared,
    #[error("edition `{id}`: `from = \"{from}\"` is not a semver version")]
    EditionFromNotSemver { id: String, from: String },
    #[error("editions `{first}` and `{second}` share {shared}")]
    EditionsShare {
        first: String,
        second: String,
        shared: crate::editions::Shared,
    },
    #[error(
        "edition `{id}`: its book `{}` must be a path relative to {PUBLISH_FILENAME}",
        book.display()
    )]
    EditionBookNotRelative { id: String, book: PathBuf },
    #[error("editions `{first}` and `{second}` are both marked `authoring`; only one may be")]
    TwoAuthoringEditions { first: String, second: String },
    #[error(
        "release `{version}` is older than every edition: the first, `{edition}`, starts at `{from}`"
    )]
    ReleaseBeforeFirstEdition {
        version: String,
        edition: String,
        from: String,
    },
    #[error(
        "edition `{id}` covers no release before the next edition starts, and only the last edition may be unreleased"
    )]
    EmptyEdition { id: String },
    #[error("[editions.toolchain] pins `{tool}` in a way it cannot be installed: it {conflict}")]
    ToolchainPin {
        tool: String,
        conflict: crate::editions::PinConflict,
    },
    #[error(
        "[publishing].output_dir `{}` must lie inside [editions].output_dir `{}` and outside its `book/` directory, since the book and the schema docs link to each other by relative path",
        schema.display(),
        site.display()
    )]
    SchemaOutsideSite { schema: PathBuf, site: PathBuf },
    #[error(
        "edition `{edition}`: its book `{}` lies inside [editions].output_dir `{}`, which the editions build writes over",
        book.display(),
        site.display()
    )]
    BookInsideSite {
        edition: String,
        book: PathBuf,
        site: PathBuf,
    },
    #[error(
        "[publishing].site_root_url = `{value}` is set, but with [editions] each version's brand links to its edition; remove it"
    )]
    SiteRootUrlWithEditions { value: String },
    #[error(
        "the schema docs' output directory `{}` must lie inside [editions].output_dir `{}` and outside its `book/`, or the edition brand links cannot reach the book",
        output.display(),
        site.display()
    )]
    OutputOutsideSite { output: PathBuf, site: PathBuf },
}

/// Whether a configured value may become one directory name in the
/// publish output tree: non-empty, no path separators, and not the
/// `.`/`..` traversal names. Version labels, the edge label, and page
/// directories all pass through this — one rule for every path segment
/// the publish tree writes.
pub(crate) fn is_single_path_segment(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && !s.contains(['/', '\\'])
}

/// The full gate a value passes before it may become one fresh
/// directory name in the publish output tree: a single path segment,
/// and not the reserved `current`. Version labels, the edge label, and
/// every page directory — configured or defaulted — go through here.
fn require_fresh_segment(what: &str, value: &str) -> Result<(), PublishError> {
    if !is_single_path_segment(value) {
        return Err(not_a_segment(what, value));
    }
    if value == "current" {
        return Err(PublishError::InvalidSegment {
            what: what.to_string(),
            value: value.to_string(),
            problem: "`current` is reserved for the alias directory".to_string(),
        });
    }
    Ok(())
}

/// The refusal of `value`, which is not one path segment, as `what`.
pub(crate) fn not_a_segment(what: &str, value: &str) -> PublishError {
    PublishError::InvalidSegment {
        what: what.to_string(),
        value: value.to_string(),
        problem: "it must be a single path segment (no `/`, `.`, or `..`)".to_string(),
    }
}

/// Which component of a semver version to bump.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BumpLevel {
    Patch,
    Minor,
    Major,
}

/// Top-level structure of `panschema-publish.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishConfig {
    pub schema: SchemaInfo,
    pub files: FileMapping,
    /// Optional multi-version doc-publish orchestration config. Absent
    /// for single-version schemas; presence enables `panschema publish`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publishing: Option<PublishingConfig>,
    /// Per-prefix overrides for the upstream-label source URL,
    /// keyed by prefix name. Entries win over the built-in map.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub label_sources: std::collections::BTreeMap<String, String>,
    /// Optional mdbook→schema cross-link config, consumed by the
    /// `mdbook-panschema install` command. Absent means the feature is
    /// off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub book_link: Option<BookLinkConfig>,
    /// Zero-or-more instance graphs published alongside the schema
    /// (`[[instances]]`). Every entry embeds in the schema page behind the
    /// dataset selector, and the one marked `default` opens first
    /// (ADR-009); each version renders its own ref's data file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<InstanceEntry>,
    /// Optional book-editions config, consumed by `mdbook-panschema
    /// editions`. Requires `[publishing]`, whose release list it reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editions: Option<EditionsConfig>,
}

/// `[editions]` — the editions the author declares and where they land.
///
/// Each `[[editions.edition]]` is a book directory on the edge ref covering
/// the releases from its `from` up to the next edition's, so the spans
/// partition `[publishing]`'s release list. Unknown keys are rejected so a
/// typo'd setting fails loudly instead of silently reverting to its
/// default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditionsConfig {
    /// The site root, relative to the publish spec. Editions land in
    /// `<output_dir>/book/<id>/` and the current edition is copied to
    /// `<output_dir>/`. `[publishing].output_dir` must lie inside it.
    #[serde(default = "default_editions_output_dir")]
    pub output_dir: PathBuf,
    /// The tools every edition builds with; those it leaves out come
    /// from `PATH`.
    #[serde(
        default,
        skip_serializing_if = "crate::editions::ToolchainPins::is_empty"
    )]
    pub toolchain: crate::editions::ToolchainPins,
    /// The declared editions, in any order.
    #[serde(default, rename = "edition", skip_serializing_if = "Vec::is_empty")]
    pub editions: Vec<DeclaredEdition>,
}

/// One `[[editions.edition]]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredEdition {
    /// The edition's directory under `book/`, one path segment.
    pub id: String,
    /// What the switcher and the banner call the edition; the id when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The directory holding the edition's `book.toml`, relative to the
    /// publish spec.
    pub book: PathBuf,
    /// The first release the edition covers.
    pub from: String,
    /// Whether new chapters and listings go into this edition. The last
    /// edition is the authoring one when none says so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub authoring: bool,
}

impl EditionsConfig {
    /// Refuse editions that cannot be built or planned, and a
    /// schema-docs directory the book cannot reach by relative path. With
    /// the release list known, the partition is checked too; one left to
    /// the tags is checked by [`crate::editions::plan`] once they are read.
    pub(crate) fn validate(&self, publishing: &PublishingConfig) -> Result<(), PublishError> {
        let spans = self.check(publishing)?;
        if let (Some(versions), Some(edge)) = (&publishing.versions, &publishing.edge) {
            crate::editions::editions_of(&spans, versions, edge)?;
        }
        Ok(())
    }

    /// Every check that needs no release list, returning the declared
    /// editions oldest first. The declarations come first, so a spec
    /// that declares no edition is told what to add before anything else.
    pub(crate) fn check(
        &self,
        publishing: &PublishingConfig,
    ) -> Result<Vec<crate::editions::Span<'_>>, PublishError> {
        use std::path::Component;
        let spans = crate::editions::declared(&self.editions)?;
        if publishing.edge.is_none() {
            return Err(PublishError::EditionsWithoutEdge);
        }
        let site = lexical_components(&self.output_dir);
        let schema = lexical_components(&publishing.output_dir);
        // `book` matches in any case: on a case-insensitive filesystem
        // `Book/` is the editions' directory.
        let schema_inside = schema.len() > site.len()
            && schema.starts_with(&site)
            && schema[site.len()] != Component::ParentDir
            && !schema[site.len()].as_os_str().eq_ignore_ascii_case("book");
        if !schema_inside {
            return Err(PublishError::SchemaOutsideSite {
                schema: publishing.output_dir.clone(),
                site: self.output_dir.clone(),
            });
        }
        // Each version's brand goes to its edition, so a configured
        // site_root_url would be ignored; refusing it says so.
        if publishing.site_root_url != default_site_root_url() {
            return Err(PublishError::SiteRootUrlWithEditions {
                value: publishing.site_root_url.clone(),
            });
        }
        // The build replaces `<site>/book/` and writes the current edition
        // over `<site>/`, so a book source anywhere in there is lost.
        for edition in &self.editions {
            let book = lexical_components(&edition.book);
            let book_inside =
                book.starts_with(&site) && book.get(site.len()) != Some(&Component::ParentDir);
            if book_inside {
                return Err(PublishError::BookInsideSite {
                    edition: edition.id.clone(),
                    book: edition.book.clone(),
                    site: self.output_dir.clone(),
                });
            }
        }
        if let Some((tool, conflict)) = self.toolchain.conflict() {
            return Err(PublishError::ToolchainPin { tool, conflict });
        }
        Ok(spans)
    }
}

/// `path`'s components with `.` dropped and each `..` cancelling the
/// directory before it, so `./site/` and `site`, or `site/x/../schema` and
/// `site/schema`, compare equal. A leading `..` has nothing to cancel and
/// stays.
pub(crate) fn lexical_components(path: &Path) -> Vec<std::path::Component<'_>> {
    use std::path::Component;
    let mut out: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.last(), Some(Component::Normal(_))) => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn default_editions_output_dir() -> PathBuf {
    PathBuf::from("site")
}

/// One `[[instances]]` entry: a named instance-data file published with
/// the schema. Unknown keys are rejected so a typo'd setting fails
/// loudly instead of silently reverting to its default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceEntry {
    /// Dataset identity (the directory name once sibling instance pages
    /// exist).
    pub name: String,
    /// Path to the LinkML instance-data file, relative to the publish
    /// spec's location.
    pub data: PathBuf,
    /// Open the page on this dataset. At most one entry may set it; with
    /// none set, the first declared entry opens.
    #[serde(default)]
    pub default: bool,
    /// Names a `[schemas.<dep>]` dependency from the repo's manifest.
    /// The dataset then publishes on that dependency's page instead of
    /// the own-schema page; entries naming the same dependency share
    /// one page. `None` keeps the dataset on the own-schema page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
}

/// `[schema]` table — identity and versioning metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaInfo {
    /// Schema package name (matches the dict key in consumer `[schemas]`).
    pub name: String,
    /// Schema version (matches the git tag for `github:` sources, modulo `v` prefix).
    pub version: String,
    /// LinkML spec version this schema targets.
    pub linkml: String,
}

/// `[files]` table — where the schema's content lives within the repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMapping {
    /// Path to the main schema file, relative to the publish-spec's location.
    pub main: PathBuf,
}

/// `[book_link]` — mdbook→schema cross-link config. Read by
/// `mdbook-panschema install` to bake the schema-docs location and
/// button label into the toolbar asset it drops into an mdbook book.
/// The reverse direction of `[publishing].site_root_url`.
///
/// Two spellings parse, because every book that exists today writes the
/// first one:
///
/// - `[book_link]` — one target, with an `enabled` switch. Unchanged.
/// - `[[book_link]]` — one entry per schema the book fronts. Writing an
///   entry is itself the opt-in, so there is no `enabled` to set; an
///   empty list means off.
///
/// Consumers read [`BookLinkConfig::entries`] and
/// [`BookLinkConfig::enabled`] rather than matching on the shape, so the
/// difference stops at the parse boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum BookLinkConfig {
    /// `[[book_link]]` — one entry per schema.
    List(Vec<BookLinkEntry>),
    /// `[book_link]` — the single-target table form.
    Single(BookLinkTable),
}

/// Dispatch on the written shape — an array is the list form, anything
/// else the table form — rather than deriving `untagged`.
///
/// Two reasons, both about being wrong loudly rather than quietly. Serde
/// can build a struct from a *sequence*, and every field of
/// [`BookLinkTable`] has a default, so an untagged derive matches
/// `book_link = []` against `Single` and yields one link out of an empty
/// list. And an untagged derive reports only "data did not match any
/// variant" — a typo'd key in an entry would tell the author nothing about
/// which key, where the table form has always named it.
impl<'de> Deserialize<'de> for BookLinkConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error as _;
        let value = toml::Value::deserialize(deserializer)?;
        match value {
            toml::Value::Array(_) => Vec::<BookLinkEntry>::deserialize(value)
                .map(BookLinkConfig::List)
                .map_err(D::Error::custom),
            other => BookLinkTable::deserialize(other)
                .map(BookLinkConfig::Single)
                .map_err(D::Error::custom),
        }
    }
}

impl BookLinkEntry {
    /// The directory holding every version's docs, when the entry points
    /// at the `current/` alias inside it (`schema/` for
    /// `schema/current/`, and the root for a bare `current/`).
    pub(crate) fn versions_root(&self) -> Option<&str> {
        self.schema_path
            .strip_suffix("current/")
            .filter(|root| root.is_empty() || root.ends_with('/'))
    }
}

impl BookLinkConfig {
    /// Every configured link, in declaration order — what was written,
    /// independent of whether the feature is switched on.
    pub fn entries(&self) -> Vec<BookLinkEntry> {
        match self {
            BookLinkConfig::Single(t) => vec![BookLinkEntry {
                schema_path: t.schema_path.clone(),
                label: t.label.clone(),
            }],
            BookLinkConfig::List(entries) => entries.clone(),
        }
    }

    /// Whether `install` should do anything.
    ///
    /// The table form has an explicit switch, because a bare `[book_link]`
    /// header must not turn the button on by itself. The list form has
    /// none: writing an entry is the opt-in, so an empty list is the only
    /// way to be off.
    pub fn enabled(&self) -> bool {
        match self {
            BookLinkConfig::Single(t) => t.enabled,
            BookLinkConfig::List(entries) => !entries.is_empty(),
        }
    }
}

/// The `[book_link]` table form: one target plus a master switch.
///
/// Unknown keys are rejected so a typo'd setting fails loudly instead
/// of silently reverting to its default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookLinkTable {
    /// Master switch — `install` is a no-op unless this is `true`.
    #[serde(default)]
    pub enabled: bool,
    /// Book-relative path to the schema docs the button links to.
    #[serde(default = "default_book_link_schema_path")]
    pub schema_path: String,
    /// Button aria-label / tooltip / prose text.
    #[serde(default = "default_book_link_label")]
    pub label: String,
}

/// One `[[book_link]]` entry: a schema-docs page the book links out to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookLinkEntry {
    /// Book-relative path to this schema's docs.
    #[serde(default = "default_book_link_schema_path")]
    pub schema_path: String,
    /// The entry's label — the button's tooltip when it is the only one,
    /// and its name in the drop-down when it is not.
    #[serde(default = "default_book_link_label")]
    pub label: String,
}

fn default_book_link_schema_path() -> String {
    "schema/current/".to_string()
}

fn default_book_link_label() -> String {
    "Schema reference".to_string()
}

/// `[publishing]` table — multi-version doc orchestration config. Drives
/// `panschema publish`: which git refs to build, where they land on disk,
/// and which version the `current/` alias points to. Defaults are chosen
/// so an empty block works out-of-the-box: the versions are the
/// repository's release tags and the current one is the newest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishingConfig {
    /// Git tag names whose docs should be built, in the order the version
    /// dropdown lists them. Omitted, every tag of the form `v<semver>` in
    /// the repository, oldest first, read when a publish starts
    /// ([`Self::resolve_releases`]), so a tag pushed on an old line
    /// publishes without a commit listing it. Each must resolve via
    /// `git rev-parse` (validated at extraction time, not parse time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub versions: Option<Vec<String>>,
    /// Optional ref (branch or commit-ish) whose HEAD is also built.
    /// `None` means skip the edge build. Typical value: `"main"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<String>,
    /// Alias target — `current/` mirrors this version's output. Must be
    /// in `versions` OR equal `edge`. Omitted, the newest release among
    /// the versions (a pre-release never stands as current), else the
    /// edge. Checked at parse time when `versions` is listed too, and
    /// otherwise once the tags are read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// URL template for cross-version links. `{version}` placeholder is
    /// substituted with the target version's ref name. Defaults to
    /// `"../{version}/"`, a parent-relative form that resolves correctly
    /// regardless of deploy depth — set to an absolute pattern only when
    /// the consumer specifically needs one (e.g. a non-standard host
    /// where parent-relative wouldn't reach the right subtree).
    #[serde(default = "default_url_pattern")]
    pub url_pattern: String,
    /// URL the header brand link points to from each per-version page.
    /// Default `"../current/"` — points to the canonical current-version
    /// docs within the publish output, symmetric with `url_pattern`'s
    /// parent-relative default. Override when the publish output is
    /// nested under a parent site (e.g. `"../../"` to escape into a
    /// containing book) or when an absolute URL is genuinely needed.
    /// With `[editions]`, each version's page links to the edition of
    /// the book that describes it instead, and setting this is refused.
    #[serde(default = "default_site_root_url")]
    pub site_root_url: String,
    /// The site identity the header brand link carries, on every page
    /// of the publish output — the own page and each dependency page
    /// alike. Unset, each page's brand falls back to its schema's
    /// title, which reads as one site per schema; set it when a parent
    /// site (a book) fronts the pages and the brand should name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_title: Option<String>,
    /// Where per-version subdirs land, relative to the publish spec.
    #[serde(default = "default_output_dir")]
    pub output_dir: PathBuf,
    /// Output format — reserved for future writer fan-out.
    #[serde(default = "default_format")]
    pub format: String,
    /// Page composition: which half of the page leads.
    #[serde(default)]
    pub layout: crate::html_writer::PageLayout,
    /// Render the schema reference sections — the schema graph and the
    /// class/slot/enumeration/type cards. `false` builds the page around
    /// its data alone.
    #[serde(default = "default_schema_sections")]
    pub schema_sections: bool,
    /// Per-dependency-page settings, keyed by the dependency name the
    /// page renders (`[publishing.pages.<dep>]`). A table may only name
    /// a dependency some `[[instances]]` entry publishes to; pages for
    /// unconfigured dependencies use every default.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub pages: std::collections::BTreeMap<String, PageConfig>,
}

/// One `[publishing.pages.<dep>]` table: where a dependency's page
/// lives inside the output tree and how it composes. Unknown keys are
/// rejected so a typo'd setting fails loudly instead of silently
/// reverting to its default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct PageConfig {
    /// Directory the page's version tree lands in, relative to (and
    /// always inside) the publish output dir. Defaults to the
    /// dependency's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// Page composition: which half of the page leads. Defaults to the
    /// own page's default, not the own page's setting — each page
    /// composes independently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<crate::html_writer::PageLayout>,
    /// Render the schema reference sections on this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_sections: Option<bool>,
}

fn default_schema_sections() -> bool {
    true
}

fn default_url_pattern() -> String {
    // Parent-relative so cross-version links resolve correctly at any
    // deploy depth. An absolute pattern like `/schema/{version}/` would
    // 404 on subpath deploys (GitHub Pages, anything not at a domain
    // root). Consumers who genuinely need an absolute URL can still
    // override `url_pattern` in the manifest.
    "../{version}/".to_string()
}

fn default_site_root_url() -> String {
    // Parent-relative within the publish output so it resolves regardless
    // of deploy depth, and points at the canonical current-version page —
    // symmetric with `url_pattern`'s `../{version}/` default. Override
    // when the publish output is nested under a parent site (e.g.
    // scimantic-schema lays the publish dir under a book; `"../../"`
    // escapes back to the book root).
    "../current/".to_string()
}

fn default_output_dir() -> PathBuf {
    PathBuf::from("site/schema")
}

fn default_format() -> String {
    "html".to_string()
}

/// A tag's prefix (`v`, `V`, or none) and its semver version, for a tag
/// that has one: the one reading of a tag that the derived release list,
/// the default current, and the edition grouping share.
pub(crate) fn tag_semver(tag: &str) -> Option<(&str, semver::Version)> {
    let prefix = if tag.starts_with(['v', 'V']) {
        &tag[..1]
    } else {
        ""
    };
    let version = semver::Version::parse(&tag[prefix.len()..]).ok()?;
    Some((prefix, version))
}

/// The error for a tag listing that failed; `git` missing from PATH has
/// its own message, as it does for every other git read here.
fn tags_error(repo_root: &Path, e: std::io::Error) -> PublishError {
    match classify_git_spawn_error(e) {
        PublishError::Io(e) => PublishError::TagsUnreadable {
            repo_root: repo_root.to_path_buf(),
            message: e.to_string(),
        },
        other => other,
    }
}

/// Every tag of the form `v<semver>` (`v` or `V`) in `repo_root`, oldest
/// first. A shallow clone is refused: its tags are whatever the fetch
/// brought, and a list read from them would quietly shrink the site.
fn semver_tags(repo_root: &Path) -> Result<Vec<String>, PublishError> {
    let git =
        |args: &[&str]| run_git_capture(repo_root, args).map_err(|e| tags_error(repo_root, e));
    if git(&["rev-parse", "--is-shallow-repository"])?.trim() == "true" {
        return Err(PublishError::ShallowRepository {
            repo_root: repo_root.to_path_buf(),
        });
    }
    let mut tags: Vec<(semver::Version, String)> = git(&["tag", "--list"])?
        .lines()
        .filter_map(|tag| {
            let (prefix, version) = tag_semver(tag)?;
            (!prefix.is_empty()).then(|| (version, tag.to_string()))
        })
        .collect();
    tags.sort();
    Ok(tags.into_iter().map(|(_, tag)| tag).collect())
}

/// `tag`'s version when the tag names a release. A pre-release is never
/// one, and a tag that is not semver cannot be ranked.
pub(crate) fn release_version(tag: &str) -> Option<semver::Version> {
    let (_, version) = tag_semver(tag)?;
    version.pre.is_empty().then_some(version)
}

/// The newest release among `versions`.
pub(crate) fn newest_release(versions: &[String]) -> Option<String> {
    versions
        .iter()
        .filter_map(|tag| Some((release_version(tag)?, tag)))
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, tag)| tag.clone())
}

impl PublishingConfig {
    /// The release list, settled: the versions and the current one. A
    /// list left to the tags and not yet read is a caller that skipped
    /// [`Self::resolve_releases`].
    pub fn releases(&self) -> Result<(&[String], &str), PublishError> {
        match (&self.versions, &self.current) {
            (Some(versions), Some(current)) => Ok((versions, current)),
            _ => Err(PublishError::ReleasesUnresolved),
        }
    }

    /// This configuration with its release list settled: `versions` as
    /// listed, else every `v<semver>` tag of the repository at
    /// `repo_root` in release order; `current` as given, else the newest
    /// release among the versions, else the edge. The check that
    /// `current` is a version or the edge, which the parse could only
    /// make with both fields listed, is made here. A fully listed
    /// configuration reads nothing.
    pub fn resolve_releases(&self, repo_root: &Path) -> Result<PublishingConfig, PublishError> {
        let derived = self.versions.is_none();
        let versions = match &self.versions {
            Some(versions) => versions.clone(),
            None => semver_tags(repo_root)?,
        };
        let current = match (&self.current, newest_release(&versions)) {
            (Some(current), _) => current.clone(),
            (None, Some(release)) => release,
            (None, None) => {
                let edge = self
                    .edge
                    .clone()
                    .ok_or_else(|| PublishError::NoDefaultCurrent {
                        versions: versions.clone(),
                        derived,
                    })?;
                eprintln!(
                    "note: no release among the versions {versions:?}; the edge `{edge}` stands as current"
                );
                edge
            }
        };
        if !versions.contains(&current) && self.edge.as_deref() != Some(current.as_str()) {
            return Err(PublishError::InvalidCurrent {
                current,
                versions,
                edge: self.edge.clone(),
            });
        }
        Ok(PublishingConfig {
            versions: Some(versions),
            current: Some(current),
            ..self.clone()
        })
    }

    /// Validate cross-field invariants that pure serde can't express.
    /// Currently: `current` must appear in `versions` or equal `edge`,
    /// where both are listed; with either left to the tags the check
    /// waits for [`Self::resolve_releases`].
    fn validate(&self) -> Result<(), PublishError> {
        // A relative `site_root_url` is authored against a version
        // directory and re-based per page by prepending `../` — sound
        // only for a value that climbs. Anything else resolves
        // somewhere different on every page, so it is refused here
        // rather than published broken.
        if !is_absolute_site_root(&self.site_root_url) && !self.site_root_url.starts_with("../") {
            return Err(PublishError::InvalidSegment {
                what: "`[publishing] site_root_url`".to_string(),
                value: self.site_root_url.clone(),
                problem: "a relative value must climb out of the version directory (begin \
                          with `../`) or be absolute, so every page's brand link can reach \
                          the same site root"
                    .to_string(),
            });
        }
        if let (Some(versions), Some(current)) = (&self.versions, &self.current) {
            let in_versions = versions.contains(current);
            let matches_edge = self.edge.as_deref() == Some(current.as_str());
            if !in_versions && !matches_edge {
                return Err(PublishError::InvalidCurrent {
                    current: current.clone(),
                    versions: versions.clone(),
                    edge: self.edge.clone(),
                });
            }
        }
        for label in self.versions.iter().flatten().chain(self.edge.as_ref()) {
            require_fresh_segment("a version label", label)?;
        }
        Ok(())
    }

    /// Where dependency `dep`'s page lands, relative to the output dir:
    /// the configured `[publishing.pages.<dep>] dir`, defaulting to the
    /// dependency's name. The one derivation validation and page
    /// planning both use, so what is validated is what gets written.
    fn page_dir(&self, dep: &str) -> String {
        self.pages
            .get(dep)
            .and_then(|c| c.dir.clone())
            .unwrap_or_else(|| dep.to_string())
    }
}

impl FromStr for PublishConfig {
    type Err = PublishError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        toml::from_str::<PublishConfig>(s)?.checked()
    }
}

impl PublishConfig {
    /// The cross-field checks serde cannot express.
    fn checked(self) -> Result<Self, PublishError> {
        let cfg = self;
        if let Some(publishing) = &cfg.publishing {
            publishing.validate()?;
            cfg.validate_pages(publishing)?;
        }
        if let Some(editions) = &cfg.editions {
            let publishing = cfg
                .publishing
                .as_ref()
                .ok_or(PublishError::EditionsWithoutPublishing)?;
            editions.validate(publishing)?;
        }
        let defaults: Vec<&str> = cfg
            .instances
            .iter()
            .filter(|e| e.default)
            .map(|e| e.name.as_str())
            .collect();
        if defaults.len() > 1 {
            return Err(PublishError::MultipleDefaults {
                names: defaults.join(", "),
            });
        }
        Ok(cfg)
    }

    /// Parse a `panschema-publish.toml` from disk.
    pub fn from_path(path: &Path) -> Result<Self, PublishError> {
        let content = std::fs::read_to_string(path)?;
        content.parse()
    }

    /// Parse the `panschema-publish.toml` of a package read as a
    /// dependency. Its `[editions]` says how the package publishes its
    /// own book, which no consumer reads, and a released spec cannot be
    /// rewritten when the table's form changes, so the table is dropped
    /// before the parse.
    pub fn from_dependency_path(path: &Path) -> Result<Self, PublishError> {
        let content = std::fs::read_to_string(path)?;
        let mut spec: toml::Table = content.parse()?;
        spec.remove("editions");
        spec.try_into::<PublishConfig>()?.checked()
    }

    /// Cross-check `[publishing.pages.*]` against the `[[instances]]`
    /// entries: every configured page must have at least one dataset,
    /// and every page directory must be a fresh single path segment —
    /// not the reserved `current`, not a version or edge label, and not
    /// another page's directory.
    fn validate_pages(&self, publishing: &PublishingConfig) -> Result<(), PublishError> {
        for dep in publishing.pages.keys() {
            if !self
                .instances
                .iter()
                .any(|e| e.schema.as_deref() == Some(dep.as_str()))
            {
                return Err(PublishError::PageWithoutEntries { dep: dep.clone() });
            }
        }
        // Every page directory goes through the gate — a dependency
        // without a `[publishing.pages]` table still becomes a directory
        // (its own name), and manifest keys are arbitrary strings.
        let mut deps: Vec<&str> = Vec::new();
        for entry in &self.instances {
            if let Some(dep) = entry.schema.as_deref()
                && !deps.contains(&dep)
            {
                deps.push(dep);
            }
        }
        let mut seen_dirs = std::collections::BTreeSet::new();
        for dep in deps {
            let dir = publishing.page_dir(dep);
            let what = format!("the page directory for dependency `{dep}`");
            require_fresh_segment(&what, &dir)?;
            if publishing.versions.iter().flatten().any(|v| v == &dir)
                || publishing.edge.as_deref() == Some(dir.as_str())
            {
                return Err(PublishError::InvalidSegment {
                    what,
                    value: dir.clone(),
                    problem: format!("it collides with the version label `{dir}`"),
                });
            }
            if !seen_dirs.insert(dir.clone()) {
                return Err(PublishError::InvalidSegment {
                    what,
                    value: dir,
                    problem: "another page already uses this directory".to_string(),
                });
            }
        }
        Ok(())
    }
}

/// Create a `panschema-publish.toml` at `dir/panschema-publish.toml`.
///
/// Used by `panschema init`. Writes a hand-formatted TOML body (stable
/// key order, light blank-line layout) rather than serializing
/// [`PublishConfig`] — the round-trip would lose layout we care about
/// for a user-facing config file. Refuses to overwrite an existing
/// file unless `force` is `true`.
///
/// Returns the absolute path the file was written to.
pub fn init_publish_file(
    dir: &Path,
    name: &str,
    version: &str,
    main: &Path,
    linkml: &str,
    force: bool,
) -> Result<PathBuf, PublishError> {
    let target = dir.join(PUBLISH_FILENAME);
    if target.exists() && !force {
        return Err(PublishError::AlreadyExists {
            dir: dir.to_path_buf(),
        });
    }

    let body = format!(
        r#"[schema]
name = "{name}"
version = "{version}"
linkml = "{linkml}"

[files]
main = "{main}"
"#,
        main = main.display()
    );

    std::fs::write(&target, body)?;
    Ok(target)
}

/// Bump `[schema].version` in the publish file at `path` per `level` and
/// write the result back. Preserves comments and key order via `toml_edit`.
///
/// Returns `(old, new)` version strings.
pub fn bump_version(path: &Path, level: BumpLevel) -> Result<(String, String), PublishError> {
    use semver::Version;
    use toml_edit::DocumentMut;

    let content = std::fs::read_to_string(path)?;
    let mut doc: DocumentMut = content.parse()?;

    let old_str = doc
        .get("schema")
        .and_then(|s| s.get("version"))
        .and_then(|v| v.as_str())
        .ok_or(PublishError::MissingVersionField)?
        .to_string();

    let mut v = Version::parse(&old_str).map_err(|_| PublishError::InvalidVersion {
        value: old_str.clone(),
    })?;

    match level {
        BumpLevel::Patch => v.patch += 1,
        BumpLevel::Minor => {
            v.minor += 1;
            v.patch = 0;
        }
        BumpLevel::Major => {
            v.major += 1;
            v.minor = 0;
            v.patch = 0;
        }
    }
    // Drop any pre-release / build metadata on bump — we're cutting a stable release.
    v.pre = semver::Prerelease::EMPTY;
    v.build = semver::BuildMetadata::EMPTY;
    let new_str = v.to_string();

    doc["schema"]["version"] = toml_edit::value(new_str.as_str());
    std::fs::write(path, doc.to_string())?;

    Ok((old_str, new_str))
}

/// Resolve every git ref name in `refs` to its commit ID, keyed by the
/// name as given. On any failure, collects *every* unresolved name into
/// a single [`PublishError::RefsUnresolvable`] rather than failing fast
/// — the caller usually wants to know the full damage before retrying.
///
/// A name resolves locally first, via `git rev-parse --verify` with
/// `^{commit}` so that a name pointing at a tag object or a tree is not
/// taken for a commit. A name with no local ref is then looked up as a
/// remote-tracking branch, `refs/remotes/<remote>/<name>`: a CI checkout
/// of a tag is detached, and a full fetch brings the other branches in
/// only as remote-tracking refs, so the edge branch exists there as
/// `origin/main` and nowhere else, and the same manifest has to publish
/// from that checkout as from a branch checkout. The substitution is
/// noted on stderr, since a remote-tracking ref is only as fresh as the
/// last fetch; a name that more than one remote carries is reported as
/// unresolved rather than guessed at.
pub fn resolve_refs(
    repo_root: &Path,
    refs: &[&str],
) -> Result<std::collections::BTreeMap<String, String>, PublishError> {
    let mut resolved = std::collections::BTreeMap::new();
    let mut failed: Vec<String> = Vec::new();
    for r in refs {
        match resolve_ref(repo_root, r) {
            Some(commit) => {
                resolved.insert((*r).to_string(), commit);
            }
            None => failed.push((*r).to_string()),
        }
    }
    if !failed.is_empty() {
        return Err(PublishError::RefsUnresolvable {
            repo_root: repo_root.to_path_buf(),
            refs: failed,
        });
    }
    Ok(resolved)
}

/// One name's commit: the local ref if there is one, else the one
/// remote-tracking branch of that name. See [`resolve_refs`].
fn resolve_ref(repo_root: &Path, name: &str) -> Option<String> {
    let local = format!("{name}^{{commit}}");
    if let Ok(out) = run_git_capture(repo_root, &["rev-parse", "--verify", "--quiet", &local]) {
        return Some(out.trim().to_string());
    }
    // `for-each-ref` globs across path separators, so the listing is
    // narrowed here to refs exactly one remote deep.
    let listing = run_git_capture(
        repo_root,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/remotes/",
        ],
    )
    .ok()?;
    let mut hits = listing.lines().filter_map(|line| {
        let (refname, commit) = line.split_once(' ')?;
        let (remote, branch) = refname.strip_prefix("refs/remotes/")?.split_once('/')?;
        (branch == name).then(|| (format!("{remote}/{branch}"), commit.to_string()))
    });
    let (spelling, commit) = hits.next()?;
    if hits.next().is_some() {
        return None;
    }
    eprintln!("note: `{name}` is not a local ref; publishing it from `{spelling}`");
    Some(commit)
}

/// An extraction error naming the manifest's label for a ref, where
/// the read itself used the commit the label resolved to.
fn labelled(err: PublishError, label: &str) -> PublishError {
    match err {
        PublishError::ExtractFailed {
            repo_root,
            path,
            stderr,
            ..
        } => PublishError::ExtractFailed {
            repo_root,
            ref_: label.to_string(),
            path,
            stderr,
        },
        other => other,
    }
}

/// Extract the contents of `path_in_repo` at git ref `ref_` into a
/// fresh [`tempfile::NamedTempFile`]. Uses `git show <ref>:<path>` so
/// the working tree stays exactly as the user left it.
///
/// `path_in_repo` is interpreted relative to the repo root; pass the
/// publish-spec's `files.main` value here when the spec lives at the
/// repo root (the typical case).
///
/// Returns a [`PublishError::ExtractFailed`] when the file doesn't
/// exist at that ref or `git show` fails for any reason; the stderr
/// captured in the error gives the caller the underlying cause.
pub fn extract_main_at_ref(
    repo_root: &Path,
    ref_: &str,
    path_in_repo: &Path,
) -> Result<tempfile::NamedTempFile, PublishError> {
    let spec = format!("{ref_}:{}", path_in_repo.display());
    let output = git_in(repo_root)
        .args(["show", &spec])
        .output()
        .map_err(classify_git_spawn_error)?;
    if !output.status.success() {
        return Err(PublishError::ExtractFailed {
            repo_root: repo_root.display().to_string(),
            ref_: ref_.to_string(),
            path: path_in_repo.display().to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }

    let extension = path_in_repo
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("dat");
    let mut file = tempfile::Builder::new()
        .prefix("panschema-extract-")
        .suffix(&format!(".{extension}"))
        .tempfile()
        .map_err(PublishError::Io)?;
    use std::io::Write;
    file.write_all(&output.stdout).map_err(PublishError::Io)?;
    Ok(file)
}

/// Source for a per-version build's input schema file. Tagged
/// versions always come from a git ref; the optional edge build may
/// instead come from the working tree, for the local-preview use case
/// where the dev wants to see uncommitted edits.
#[derive(Debug, Clone, Copy)]
enum BuildSource<'a> {
    /// `label` is the manifest's spelling, for messages; `commit` is
    /// what it resolved to, which every git read uses, so a label that
    /// resolved only through its remote-tracking ref still reads.
    GitRef {
        label: &'a str,
        commit: &'a str,
    },
    WorkingTree(&'a Path),
}

/// Orchestrate the multi-version doc build described by
/// `publish_cfg`'s `[publishing]` section. For each entry in
/// `versions` (and `edge` if set), extracts the schema's main file
/// at that ref into a temp file, runs the HTML generator against it,
/// and writes output to `<output_dir>/<ref>/`. Finally copies the
/// `current` version's output to `<output_dir>/current/` so consumers
/// can link to `/schema/current/` without hard-coding a version. A
/// release list left to the repository's tags is read first
/// ([`PublishingConfig::resolve_releases`]).
///
/// `output_dir` may be relative; resolved against the caller's CWD.
///
/// Resolves all refs up-front via [`resolve_refs`] so a bad tag
/// fails fast with a single combined error rather than after a
/// partial build. Returns the number of versions built for the
/// schema's own page, the edge included.
pub fn publish_versioned(
    repo_root: &Path,
    publish_cfg: &PublishConfig,
    output_dir: &Path,
    edge_from_worktree: bool,
) -> Result<usize, PublishError> {
    let listed = publish_cfg
        .publishing
        .as_ref()
        .ok_or(PublishError::MissingPublishingSection)?;
    // The edge is held to the rule, from the files themselves when it is
    // built from the working tree and from the paths as written when it is
    // built from a ref. A released tag is published as it shipped: a path
    // its tree cannot extract is skipped with a note.
    if listed.edge.is_some() {
        if edge_from_worktree {
            check_dataset_paths(repo_root, publish_cfg)?;
        } else {
            check_dataset_paths_as_written(publish_cfg)?;
        }
    }
    let publishing = listed.resolve_releases(repo_root)?;
    publish_resolved(
        repo_root,
        publish_cfg,
        &publishing,
        output_dir,
        edge_from_worktree,
    )
    .map_err(|err| hint_if_derived(err, listed, &publishing))
}

/// Refuse an `[[instances]]` entry whose `data` leads out of the package
/// directory `pkg_dir`, through `../` or a symlink, by the check a consumer
/// applies when it names the dataset, so a producer cannot ship what every
/// consumer would refuse.
pub fn check_dataset_paths(pkg_dir: &Path, cfg: &PublishConfig) -> Result<(), PublishError> {
    for entry in &cfg.instances {
        let inside =
            crate::cache::lies_within(pkg_dir, &pkg_dir.join(&entry.data)).map_err(|e| {
                PublishError::DatasetUnreadable {
                    name: entry.name.clone(),
                    data: entry.data.clone(),
                    message: e.to_string(),
                }
            })?;
        if !inside {
            return Err(PublishError::DatasetOutsidePackage {
                name: entry.name.clone(),
                data: entry.data.clone(),
            });
        }
    }
    Ok(())
}

/// Refuse an `[[instances]]` entry whose `data`, as written, climbs out of
/// the package or is absolute. For a build from a git ref, where the
/// working tree is not what is built; a symlink in the ref's tree is not
/// seen here, and `release` catches it from the working tree before a tag.
fn check_dataset_paths_as_written(cfg: &PublishConfig) -> Result<(), PublishError> {
    match cfg.instances.iter().find(|entry| climbs_out(&entry.data)) {
        Some(entry) => Err(PublishError::DatasetOutsidePackage {
            name: entry.name.clone(),
            data: entry.data.clone(),
        }),
        None => Ok(()),
    }
}

/// Whether a relative path, read as written, leaves the directory it is
/// relative to: it is absolute, or a `..` climbs above its start.
pub(crate) fn climbs_out(path: &Path) -> bool {
    let mut depth = 0usize;
    for component in path.components() {
        match component {
            std::path::Component::Normal(_) => depth += 1,
            std::path::Component::ParentDir => match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => return true,
            },
            std::path::Component::CurDir => {}
            std::path::Component::RootDir | std::path::Component::Prefix(_) => return true,
        }
    }
    false
}

/// `err` from a run over `resolved`, the settled form of `listed`: a
/// failure on a tag the manifest never named, which `versions` can leave
/// out, says so. Any other error passes through.
pub(crate) fn hint_if_derived(
    err: PublishError,
    listed: &PublishingConfig,
    resolved: &PublishingConfig,
) -> PublishError {
    let tag = match &err {
        PublishError::ExtractFailed { ref_, .. } => ref_,
        PublishError::GenerateFailed { version, .. }
        | PublishError::ReleaseBeforeFirstEdition { version, .. } => version,
        _ => return err,
    };
    let derived = listed.versions.is_none()
        && resolved
            .versions
            .as_ref()
            .is_some_and(|versions| versions.contains(tag));
    if derived {
        PublishError::DerivedTag {
            tag: tag.clone(),
            source: Box::new(err),
        }
    } else {
        err
    }
}

/// [`publish_versioned`] once `publishing` carries its release list.
fn publish_resolved(
    repo_root: &Path,
    publish_cfg: &PublishConfig,
    publishing: &PublishingConfig,
    output_dir: &Path,
    edge_from_worktree: bool,
) -> Result<usize, PublishError> {
    let editions = edition_layout(repo_root, publish_cfg, publishing, output_dir)?;

    // Fail fast on any unresolvable ref. Combined error names every bad
    // ref at once so the user fixes all of them in one editor pass.
    // Skip the edge ref's resolution when `edge_from_worktree` is set:
    // the working-tree path is the source of truth in that mode and
    // the ref name is only used as a subdir label.
    let (versions, _) = publishing.releases()?;
    let mut all_refs: Vec<&str> = versions.iter().map(String::as_str).collect();
    if let Some(edge) = &publishing.edge
        && !edge_from_worktree
    {
        all_refs.push(edge.as_str());
    }
    let commits = resolve_refs(repo_root, &all_refs)?;

    build_pages(
        repo_root,
        publish_cfg,
        publishing,
        output_dir,
        editions.as_ref(),
        |label| {
            // An edge named like a version builds once, from the edge's
            // source.
            if edge_from_worktree && publishing.edge.as_deref() == Some(label) {
                BuildSource::WorkingTree(repo_root)
            } else {
                BuildSource::GitRef {
                    label,
                    commit: &commits[label],
                }
            }
        },
    )
}

/// Check `publish_cfg` against the settled release list, and lay out the
/// editions its pages link to.
fn edition_layout(
    repo_root: &Path,
    publish_cfg: &PublishConfig,
    publishing: &PublishingConfig,
    output_dir: &Path,
) -> Result<Option<EditionLayout>, PublishError> {
    // `publish_cfg` need not have come through the publish spec's own
    // parse, and a release list left to the tags was not known to it:
    // the checks that read the list run here against the settled one.
    publish_cfg.validate_pages(publishing)?;
    let Some(editions) = &publish_cfg.editions else {
        return Ok(None);
    };
    EditionLayout::new(
        &repo_root.join(&editions.output_dir),
        output_dir,
        &crate::editions::plan(editions, publishing)?,
        &build_order(publishing)?,
    )
    .map(Some)
}

/// The labels every page builds, in order: edge first (it heads the
/// version dropdown), then released versions in manifest order. A version
/// label equal to the edge label is one build, not two.
fn build_order(publishing: &PublishingConfig) -> Result<Vec<&str>, PublishError> {
    let (versions, _) = publishing.releases()?;
    let edge = publishing.edge.as_deref();
    Ok(edge
        .into_iter()
        .chain(
            versions
                .iter()
                .map(String::as_str)
                .filter(|v| Some(*v) != edge),
        )
        .collect())
}

/// Build every page at each label of [`build_order`] and write it under
/// `output_dir`; `source_of` says where a label's files are read from.
/// Returns the number of labels.
fn build_pages<'a>(
    repo_root: &Path,
    publish_cfg: &PublishConfig,
    publishing: &'a PublishingConfig,
    output_dir: &Path,
    editions: Option<&EditionLayout>,
    source_of: impl Fn(&'a str) -> BuildSource<'a>,
) -> Result<usize, PublishError> {
    let refs: Vec<(&str, BuildSource)> = build_order(publishing)?
        .into_iter()
        .map(|label| (label, source_of(label)))
        .collect();
    let pages = plan_pages(repo_root, publish_cfg, publishing, output_dir)?;
    let planned: Vec<PagePlan> = pages
        .iter()
        .map(|page| plan_page(repo_root, page, &refs))
        .collect();
    for (i, plan) in planned.iter().enumerate() {
        if plan.plans.is_empty() {
            continue;
        }
        let links = links_for(&planned, i, publish_cfg, publishing);
        render_page(repo_root, plan, links, publish_cfg, publishing, editions)?;
    }
    Ok(refs.len())
}

/// One published schema-docs page: the own-schema page, or one
/// dependency's page with the datasets that publish to it.
struct PageSpec<'a> {
    /// `None` is the own-schema page; `Some(dep)` renders that
    /// dependency's schema.
    dep: Option<String>,
    /// Where the page's version tree lands. The own page sits at the
    /// output root; every dependency page in a directory inside it,
    /// derived by [`PublishingConfig::page_dir`] — the same derivation
    /// sibling links use, so what links navigate into is what was
    /// written.
    out_dir: PathBuf,
    entries: Vec<&'a InstanceEntry>,
    instances_first: bool,
    schema_sections: bool,
}

/// Group the `[[instances]]` entries into pages and cross-check every
/// named dependency against the repo's `panschema.toml` — publishing to
/// a dependency the manifest doesn't declare is a configuration error,
/// caught before any output is written.
fn plan_pages<'a>(
    repo_root: &Path,
    publish_cfg: &'a PublishConfig,
    publishing: &PublishingConfig,
    output_dir: &Path,
) -> Result<Vec<PageSpec<'a>>, PublishError> {
    let mut pages: Vec<PageSpec<'a>> = vec![PageSpec {
        dep: None,
        out_dir: output_dir.to_path_buf(),
        entries: Vec::new(),
        instances_first: publishing.layout == crate::html_writer::PageLayout::InstancesFirst,
        schema_sections: publishing.schema_sections,
    }];

    // The manifest is consulted only once some entry names a dependency
    // — a publish with no dependency pages must not fail on a manifest
    // it never needed (one written for a newer panschema, say).
    let mut manifest: Option<Option<crate::manifest::Manifest>> = None;

    for entry in &publish_cfg.instances {
        let Some(dep) = &entry.schema else {
            pages[0].entries.push(entry);
            continue;
        };
        let loaded = match &manifest {
            Some(m) => m,
            None => {
                let path = repo_root.join(crate::manifest::MANIFEST_FILENAME);
                let m = if path.is_file() {
                    Some(crate::manifest::Manifest::from_path(&path).map_err(|e| {
                        PublishError::ManifestUnreadable {
                            message: e.to_string(),
                        }
                    })?)
                } else {
                    None
                };
                manifest.insert(m)
            }
        };
        let declared = loaded.as_ref().is_some_and(|m| m.schemas.contains_key(dep));
        if !declared {
            let reason = if loaded.is_some() {
                format!(
                    "the repo's {} declares no [schemas.{dep}]",
                    crate::manifest::MANIFEST_FILENAME
                )
            } else {
                format!(
                    "the repo has no {} manifest to declare it in",
                    crate::manifest::MANIFEST_FILENAME
                )
            };
            return Err(PublishError::UnknownDependency {
                entry: entry.name.clone(),
                dep: dep.clone(),
                reason,
            });
        }
        match pages.iter_mut().find(|p| p.dep.as_ref() == Some(dep)) {
            Some(page) => page.entries.push(entry),
            None => {
                let cfg = publishing.pages.get(dep);
                pages.push(PageSpec {
                    dep: Some(dep.clone()),
                    out_dir: output_dir.join(publishing.page_dir(dep)),
                    entries: vec![entry],
                    instances_first: cfg.and_then(|c| c.layout)
                        == Some(crate::html_writer::PageLayout::InstancesFirst),
                    schema_sections: cfg.and_then(|c| c.schema_sections).unwrap_or(true),
                });
            }
        }
    }
    Ok(pages)
}

/// A schema or data file pinned down for one ref's build — either
/// extracted out of git into a tempfile, or already on disk (the
/// working tree, or a resolved dependency package).
enum Materialized {
    Extracted(tempfile::NamedTempFile),
    OnDisk(PathBuf),
}

impl Materialized {
    fn path(&self) -> &Path {
        match self {
            Materialized::Extracted(f) => f.path(),
            Materialized::OnDisk(p) => p.as_path(),
        }
    }
}

/// Whether `path_in_repo` exists at `ref_` — a metadata-only probe
/// (`git cat-file -e`), so a page's presence at a ref can be decided
/// without extracting content or holding open files.
fn exists_at_ref(repo_root: &Path, ref_: &str, path_in_repo: &Path) -> bool {
    let spec = format!("{ref_}:{}", path_in_repo.display());
    git_in(repo_root)
        .args(["cat-file", "-e", &spec])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// One ref's contribution to one page, decided by the presence pass:
/// which files exist and where the schema comes from, held as paths
/// only — nothing is extracted until the render pass.
struct RefPlan<'a> {
    label: &'a str,
    source: BuildSource<'a>,
    /// A dependency page's resolved schema file; `None` on the own
    /// page, whose schema comes from the publish spec's `files.main`.
    dep_schema: Option<PathBuf>,
    datasets: Vec<&'a InstanceEntry>,
}

/// One page's full build plan: the refs it exists at, in dropdown
/// order. A dependency page with no live refs has an empty `plans` and
/// publishes nothing.
struct PagePlan<'a> {
    page: &'a PageSpec<'a>,
    plans: Vec<RefPlan<'a>>,
}

impl PagePlan<'_> {
    /// The refs this page exists at, in dropdown order — always derived
    /// from `plans`, so the dropdown, the current decision, and what
    /// actually renders cannot drift apart.
    fn present(&self) -> Vec<String> {
        self.plans.iter().map(|p| p.label.to_string()).collect()
    }
}

/// The presence pass for one page: decide which refs it exists at — a
/// dependency page exists only where the dependency resolves and at
/// least one of its datasets does — using metadata probes and path
/// resolution alone, so every page's version list is known before any
/// page renders. The own page builds at every ref, as it always has.
fn plan_page<'a>(
    repo_root: &Path,
    page: &'a PageSpec<'a>,
    refs: &[(&'a str, BuildSource<'a>)],
) -> PagePlan<'a> {
    let mut plans: Vec<RefPlan<'a>> = Vec::new();
    for (label, source) in refs {
        let dep_schema = match &page.dep {
            None => None,
            Some(dep) => match resolve_dep_schema_at(repo_root, *source, dep) {
                DepAtRef::Resolved(path) => Some(path),
                DepAtRef::NotDeclared => {
                    eprintln!(
                        "note: {label}: dependency `{dep}` is not declared at this ref; \
                         publishing without its page for this version"
                    );
                    continue;
                }
                DepAtRef::Failed(reason) => {
                    eprintln!(
                        "note: {label}: dependency `{dep}` cannot be published at this ref \
                         ({reason}); publishing without its page for this version"
                    );
                    continue;
                }
            },
        };

        let datasets: Vec<&InstanceEntry> = page
            .entries
            .iter()
            .copied()
            .filter(|entry| {
                let present = match source {
                    BuildSource::GitRef { commit, .. } => {
                        exists_at_ref(repo_root, commit, &entry.data)
                    }
                    BuildSource::WorkingTree(dir) => dir.join(&entry.data).is_file(),
                };
                if present {
                    return true;
                }
                let place = match source {
                    BuildSource::GitRef { label, .. } => format!("at `{label}`"),
                    BuildSource::WorkingTree(_) => "in the working tree".to_string(),
                };
                eprintln!(
                    "note: {label}: instance data `{}` not present {place}; \
                     publishing this version without that instance graph",
                    entry.data.display()
                );
                false
            })
            .collect();

        // A dependency page is its datasets; without any there is
        // nothing to publish at this ref. The own page still builds
        // dataless — the schema reference is its content.
        if let Some(dep) = &page.dep
            && datasets.is_empty()
        {
            eprintln!(
                "note: {label}: no instance data for dependency `{dep}` at this ref; \
                 publishing without its page for this version"
            );
            continue;
        }

        plans.push(RefPlan {
            label,
            source: *source,
            dep_schema,
            datasets,
        });
    }

    if let Some(dep) = &page.dep
        && plans.is_empty()
    {
        eprintln!(
            "warning: dependency `{dep}` has a page configured but no ref where both the \
             dependency and its data resolve; no page was published for it"
        );
    }

    PagePlan { page, plans }
}

/// The header nav for page `me`: every live page of the site, self
/// marked active. A site with fewer than two live pages gets no nav —
/// the policy lives here, with the mechanism, so every caller inherits
/// it. Hrefs are relative to a version directory, climbing to the
/// output root by the page's own directory depth, and target the
/// sibling's `current/` alias when [`page_current`] says it will
/// exist, else the version standing as that page's current — so no
/// link points at a directory that was not built.
fn links_for(
    planned: &[PagePlan<'_>],
    me: usize,
    publish_cfg: &PublishConfig,
    publishing: &PublishingConfig,
) -> Vec<crate::html_writer::PageLink> {
    if planned.iter().filter(|p| !p.plans.is_empty()).count() < 2 {
        return Vec::new();
    }
    let dir_of = |page: &PageSpec<'_>| page.dep.as_ref().map(|d| publishing.page_dir(d));
    let up = "../".repeat(1 + page_dir_segments(publishing, planned[me].page));
    planned
        .iter()
        .enumerate()
        .filter(|(_, q)| !q.plans.is_empty())
        .map(|(j, q)| {
            let label = match &q.page.dep {
                None => publish_cfg.schema.name.clone(),
                Some(dep) => dep.clone(),
            };
            let current = page_current(publishing, &q.present());
            let seg = if current.aliased {
                "current".to_string()
            } else {
                current.version
            };
            let href = match dir_of(q.page) {
                None => format!("{up}{seg}/"),
                Some(dir) => format!("{up}{dir}/{seg}/"),
            };
            crate::html_writer::PageLink {
                label,
                href,
                active: j == me,
            }
        })
        .collect()
}

/// Render every planned version of one page, then refresh its
/// `current/` alias. Extraction happens here, one ref at a time, so
/// the number of open files stays bounded by one ref's needs however
/// long the version list grows.
fn render_page(
    repo_root: &Path,
    plan: &PagePlan<'_>,
    links: Vec<crate::html_writer::PageLink>,
    publish_cfg: &PublishConfig,
    publishing: &PublishingConfig,
    editions: Option<&EditionLayout>,
) -> Result<(), PublishError> {
    let page = plan.page;
    let cohort = cohort_for(
        publishing,
        publish_cfg,
        page,
        &plan.present(),
        links,
        editions,
    );
    for rp in &plan.plans {
        let schema = match &rp.dep_schema {
            Some(path) => Materialized::OnDisk(path.clone()),
            None => match rp.source {
                BuildSource::GitRef { label, commit } => Materialized::Extracted(
                    extract_main_at_ref(repo_root, commit, &publish_cfg.files.main)
                        .map_err(|e| labelled(e, label))?,
                ),
                // The manifest's `files.main` is documented as relative
                // to the publish-spec's location; in the supported v1
                // layout that's the repo root. Resolve there.
                BuildSource::WorkingTree(dir) => {
                    Materialized::OnDisk(dir.join(&publish_cfg.files.main))
                }
            },
        };
        let extracted: Vec<(Materialized, &InstanceEntry)> = rp
            .datasets
            .iter()
            .filter_map(|entry| {
                let materialized = match rp.source {
                    BuildSource::GitRef { commit, .. } => {
                        extract_main_at_ref(repo_root, commit, &entry.data)
                            .ok()
                            .map(Materialized::Extracted)
                    }
                    BuildSource::WorkingTree(dir) => {
                        let path = dir.join(&entry.data);
                        path.is_file().then(|| Materialized::OnDisk(path))
                    }
                };
                if materialized.is_none() {
                    eprintln!(
                        "note: {}: instance data `{}` could not be extracted; \
                         publishing this version without that instance graph",
                        rp.label,
                        entry.data.display()
                    );
                }
                materialized.map(|m| (m, *entry))
            })
            .collect();
        let version_out = page.out_dir.join(rp.label);
        std::fs::create_dir_all(&version_out)?;
        let datasets: Vec<(&Path, &InstanceEntry)> = extracted
            .iter()
            .map(|(file, entry)| (file.path(), *entry))
            .collect();
        generate_html_for_version(rp.label, schema.path(), &version_out, &cohort, &datasets)?;
    }

    // current/ is a copy of the page-current version's output, not a
    // symlink (static hosts handle directories cleanly; symlinks are
    // flaky on GH Pages) and not a re-render (would duplicate work and
    // risk byte divergence). For the own page the source always exists:
    // `current` is validated to be in `versions` or equal `edge` before
    // anything builds, both of which were just built.
    refresh_current(&page.out_dir, publishing.releases()?.1)?;
    Ok(())
}

/// Refresh one page's `current/` alias from its `<current>` version
/// directory. The source is checked before the old alias is touched, so
/// a missing source never destroys an alias it was about to replace —
/// but an alias whose source no longer exists is stale output from a
/// previous run into the same tree, and is removed rather than left
/// serving content the version dropdown no longer offers. A page ending
/// up without an alias is said out loud here, where the state is known.
fn refresh_current(page_out: &Path, current: &str) -> Result<(), PublishError> {
    let src = page_out.join(current);
    let dst = page_out.join("current");
    if !src.is_dir() {
        if dst.is_dir() {
            std::fs::remove_dir_all(&dst)?;
        }
        eprintln!(
            "note: `{current}` was not built for the page at `{}`; it publishes without a \
             current/ alias",
            page_out.display()
        );
        return Ok(());
    }
    if dst.exists() {
        std::fs::remove_dir_all(&dst)?;
    }
    copy_dir_recursive(&src, &dst)?;
    Ok(())
}

/// Resolve dependency `dep`'s main schema file as pinned at one ref:
/// the ref's own `panschema.toml` names the source, so a historical
/// page shows the contract as it was. `github:` sources resolve from
/// the local cache only — publish never fetches over the network —
/// and `path:` sources resolve against the working tree, since a path
/// dependency carries no pin to honor.
///
/// The two skip outcomes are different facts and print differently: a
/// ref that predates the dependency is quiet history, while a declared
/// dependency that fails to resolve — a cold cache, a corrupt package,
/// a malformed manifest at the ref — carries the resolver's own message
/// so the fix (often `panschema fetch`) reaches the user.
enum DepAtRef {
    Resolved(PathBuf),
    /// No manifest at this ref, or the dependency not declared there —
    /// the ref predates the page.
    NotDeclared,
    /// The dependency is declared at this ref but unusable; the reason
    /// to print.
    Failed(String),
}

fn resolve_dep_schema_at(repo_root: &Path, source: BuildSource<'_>, dep: &str) -> DepAtRef {
    let manifest = match content_at(
        repo_root,
        source,
        Path::new(crate::manifest::MANIFEST_FILENAME),
    ) {
        ContentAt::Absent => return DepAtRef::NotDeclared,
        ContentAt::Unreadable(e) => {
            return DepAtRef::Failed(format!("the ref's panschema.toml is unreadable: {e}"));
        }
        ContentAt::Content(content) => match content.parse::<crate::manifest::Manifest>() {
            Ok(m) => m,
            Err(e) => {
                return DepAtRef::Failed(format!("the ref's panschema.toml does not parse: {e}"));
            }
        },
    };
    let Some(dep_spec) = manifest.schemas.get(dep) else {
        return DepAtRef::NotDeclared;
    };
    // The manifest's parsed source kind decides whether a pin exists to
    // honor. The lock entry's own spelling never does: a stale entry
    // left from before a dependency switched to `path:` must not gate
    // the working tree, and one recorded as `path:` must not let a
    // pinned source escape the gate.
    let pinned =
        crate::source::SchemaSource::from_dep(dep, dep_spec).is_ok_and(|source| source.is_pinned());
    let resolved = match crate::source::resolve_dep(dep, dep_spec, repo_root, &OfflineTarballs) {
        Ok(resolved) => resolved,
        Err(e) => return DepAtRef::Failed(e.to_string()),
    };

    // The ref's committed lockfile is the contract the page claims to
    // show; cached content that fails its checksum must not render as
    // "the contract as it was". A ref without a lockfile (or without an
    // entry for this dependency) publishes ungated, as before locking —
    // but a lockfile that is present and broken refuses the page, since
    // failing open would disable the gate exactly when a hand-edit or
    // version skew makes it matter.
    if pinned {
        match content_at(
            repo_root,
            source,
            Path::new(crate::lockfile::LOCKFILE_FILENAME),
        ) {
            ContentAt::Absent => {}
            ContentAt::Unreadable(e) => {
                return DepAtRef::Failed(format!("the ref's panschema.lock is unreadable: {e}"));
            }
            ContentAt::Content(content) => match content.parse::<crate::lockfile::Lockfile>() {
                Err(e) => {
                    return DepAtRef::Failed(format!(
                        "the ref's panschema.lock does not parse: {e}"
                    ));
                }
                Ok(lockfile) => {
                    if let Some(reason) = lockfile_drift(&lockfile, dep, dep_spec, &resolved) {
                        return DepAtRef::Failed(reason);
                    }
                }
            },
        }
    }
    DepAtRef::Resolved(resolved.schema_path)
}

/// One repo file's content as of a build source: read from the ref's
/// tree, or from the working tree. Absence — often legitimate history —
/// is distinguished from a file that is present but cannot be read,
/// which callers surface rather than swallow.
enum ContentAt {
    Absent,
    Content(String),
    Unreadable(String),
}

fn content_at(repo_root: &Path, source: BuildSource<'_>, rel: &Path) -> ContentAt {
    match source {
        BuildSource::GitRef { commit, .. } => {
            if !exists_at_ref(repo_root, commit, rel) {
                return ContentAt::Absent;
            }
            let spec = format!("{commit}:{}", rel.display());
            match run_git_capture(repo_root, &["show", &spec]) {
                Ok(content) => ContentAt::Content(content),
                Err(e) => ContentAt::Unreadable(e.to_string()),
            }
        }
        BuildSource::WorkingTree(dir) => {
            let path = dir.join(rel);
            if !path.is_file() {
                return ContentAt::Absent;
            }
            match std::fs::read_to_string(&path) {
                Ok(content) => ContentAt::Content(content),
                Err(e) => ContentAt::Unreadable(e.to_string()),
            }
        }
    }
}

/// Why the ref's lockfile refuses the resolved dependency, if it does.
/// `None` passes: the entry agrees with the ref's own manifest and the
/// cached content matches its checksum — or the lockfile never
/// recorded this dependency, which publishes ungated. An entry that
/// disagrees with the manifest is reported as a stale lock, never as
/// drifted content: the cache may be pristine, and no fetch can repair
/// a committed historical lockfile.
fn lockfile_drift(
    lockfile: &crate::lockfile::Lockfile,
    dep: &str,
    dep_spec: &crate::manifest::SchemaDep,
    resolved: &crate::source::Resolved,
) -> Option<String> {
    let entry = lockfile.entry(dep)?;
    let manifest_spec = crate::source::SchemaSource::from_dep(dep, dep_spec)
        .ok()
        .map(|s| s.source_spec());
    if manifest_spec.as_deref() != Some(entry.source.as_str()) {
        return Some(format!(
            "the ref's lockfile records source `{}` where its manifest declares `{}` — \
             the lock is stale relative to the manifest at this ref (re-run \
             `panschema fetch` before tagging)",
            entry.source,
            manifest_spec.unwrap_or_default(),
        ));
    }
    if let Some(locked_version) = &entry.version
        && locked_version != &resolved.version
    {
        return Some(format!(
            "the ref's lockfile records version {locked_version} where its manifest pins \
             {} — the lock is stale relative to the manifest at this ref (re-run \
             `panschema fetch` before tagging)",
            resolved.version,
        ));
    }
    let content = match crate::lockfile::Content::of(&resolved.schema_path, &resolved.pkg_dir) {
        Ok(content) => content,
        Err(e) => return Some(format!("the cached package could not be checksummed: {e}")),
    };
    match entry.content_drift(content)? {
        crate::lockfile::ContentDrift::MainFile { locked, observed } => Some(format!(
            "the cached content fails the ref's lockfile checksum (locked {locked}, cached \
             {observed}) — a re-published tag or an edited cache; `panschema fetch \
             --check` inspects"
        )),
        crate::lockfile::ContentDrift::Package { locked, observed } => Some(format!(
            "a cached file beside the main schema fails the ref's lockfile package \
             checksum (locked {locked}, cached {observed}) — a re-published tag or an \
             edited cache; `panschema fetch --check` inspects"
        )),
    }
}

/// A [`crate::source::TarballSource`] that refuses to fetch: handed to
/// [`crate::source::resolve_github`], it turns resolution into a pure
/// cache lookup, keeping publish reproducible offline. The error names
/// the fix.
struct OfflineTarballs;

impl crate::source::TarballSource for OfflineTarballs {
    fn fetch(
        &self,
        owner: &str,
        repo: &str,
        tag: &str,
        _sink: &mut dyn std::io::Write,
    ) -> Result<(), crate::source::TarballFetchError> {
        Err(crate::source::TarballFetchError::Network {
            owner: owner.to_string(),
            repo: repo.to_string(),
            tag: tag.to_string(),
            source: "publish resolves dependencies from the local cache only; \
                     run `panschema fetch` first"
                .into(),
        })
    }
}

/// Builder data for [`crate::html_writer::VersionContext`]. Computed
/// once per publish run; specialised for each per-version page via
/// [`CohortContext::context_for`].
#[derive(Debug, Clone)]
struct CohortContext {
    all_versions: Vec<String>,
    current: String,
    edge: Option<String>,
    url_pattern: String,
    site_root_href: String,
    /// With `[editions]`, each built ref's brand link, pointing at the
    /// edition of the book that describes it.
    edition_brands: Option<std::collections::BTreeMap<String, String>>,
    /// The site identity for the brand link, from `[publishing]
    /// site_title`; `None` falls back to each page's schema title.
    site_title: Option<String>,
    label_sources: std::collections::BTreeMap<String, String>,
    /// Page composition, from `[publishing]`: instance section first?
    instances_first: bool,
    /// Page composition, from `[publishing]`: schema reference rendered?
    schema_sections: bool,
    /// The site's pages for the header nav; empty on single-page sites.
    page_links: Vec<crate::html_writer::PageLink>,
}

/// One page's version context. `present` is the page's build list —
/// already in dropdown order (edge first, then released versions in
/// manifest order), already filtered to the refs where the page exists,
/// so the dropdown offers exactly what was built. A page absent at the
/// configured current treats its first present *released* ref as
/// current — never the edge build, which is unreleased by definition —
/// and, since such a page publishes without a `current/` alias, its
/// default brand link points at that version directly instead of at an
/// alias that does not exist.
fn cohort_for(
    publishing: &PublishingConfig,
    publish_cfg: &PublishConfig,
    page: &PageSpec<'_>,
    present: &[String],
    page_links: Vec<crate::html_writer::PageLink>,
    editions: Option<&EditionLayout>,
) -> CohortContext {
    let current = page_current(publishing, present);
    let site_root_href = if publishing.site_root_url == default_site_root_url() {
        // The default resolves inside each page's own version tree, so
        // it means the same thing at any depth.
        if current.aliased {
            publishing.site_root_url.clone()
        } else {
            format!("../{}/", current.version)
        }
    } else {
        // A configured value names a site-level destination authored
        // against the own page's version directory; a dependency page's
        // version directory sits deeper by its page directory, so the
        // same destination needs one `../` per extra segment.
        depth_adjusted_site_root(
            &publishing.site_root_url,
            page_dir_segments(publishing, page),
        )
    };
    // Every built ref is a release or the edge, so the plan holds each.
    let edition_brands = editions.map(|layout| {
        present
            .iter()
            .map(|version| {
                let brand = layout
                    .brand(version, page_dir_segments(publishing, page))
                    .expect("every built ref is in the edition plan");
                (version.clone(), brand)
            })
            .collect()
    });
    CohortContext {
        all_versions: present.to_vec(),
        current: current.version,
        edge: publishing.edge.clone(),
        url_pattern: publishing.url_pattern.clone(),
        site_root_href,
        edition_brands,
        site_title: publishing.site_title.clone(),
        label_sources: publish_cfg.label_sources.clone(),
        instances_first: page.instances_first,
        schema_sections: page.schema_sections,
        page_links,
    }
}

/// Directory segments between the output root and a page's version
/// directories: 0 for the own page, one per segment of a dependency
/// page's directory — validated to a single fresh segment today, and
/// derived here for every consumer, so the cross-page nav and the
/// brand link can never disagree about a page's depth.
fn page_dir_segments(publishing: &PublishingConfig, page: &PageSpec<'_>) -> usize {
    page.dep
        .as_ref()
        .map_or(0, |dep| publishing.page_dir(dep).split('/').count())
}

/// Whether a configured URL means the same destination at any page
/// depth: root-relative, or carrying an RFC 3986 scheme at the front —
/// anchored, so a URL buried in a query or fragment never makes a
/// relative value read as absolute.
fn is_absolute_site_root(value: &str) -> bool {
    if value.starts_with('/') {
        return true;
    }
    let mut chars = value.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    for c in chars {
        match c {
            ':' => return true,
            c if c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.') => {}
            _ => return false,
        }
    }
    false
}

/// A relative site-root URL, re-based for a page whose version
/// directory sits `extra_segments` deeper than the own page's — the
/// depth the URL was authored against. Absolute URLs pass through
/// unchanged. Sound only for climbing values, which validation
/// guarantees a configured relative override to be.
fn depth_adjusted_site_root(site_root_url: &str, extra_segments: usize) -> String {
    if extra_segments == 0 || is_absolute_site_root(site_root_url) {
        return site_root_url.to_string();
    }
    format!("{}{}", "../".repeat(extra_segments), site_root_url)
}

/// One page's current-version decision, made in one place so the nav
/// links, the banner, the brand link, and the alias can never disagree
/// about it.
struct PageCurrent {
    /// The version standing as the page's current: the configured
    /// current when the page exists there, else the first present
    /// released ref in the manifest's version order — never the edge
    /// build, which is unreleased by definition — else the edge itself
    /// when it is all the page has.
    version: String,
    /// The configured current is among the page's built refs, so
    /// [`refresh_current`] will build the `current/` alias from it.
    aliased: bool,
}

fn page_current(publishing: &PublishingConfig, present: &[String]) -> PageCurrent {
    if let Some(current) = publishing.current.as_deref()
        && present.iter().any(|v| v == current)
    {
        return PageCurrent {
            version: current.to_string(),
            aliased: true,
        };
    }
    let version = present
        .iter()
        .find(|v| Some(v.as_str()) != publishing.edge.as_deref())
        .or_else(|| present.first())
        .expect("a page with no built refs is skipped before rendering")
        .clone();
    PageCurrent {
        version,
        aliased: false,
    }
}

/// Where the editions sit relative to where the schema docs land, so a
/// version page can link to its edition: `climb` directories up from a
/// version directory of the own page to the site root, then
/// `book/<label>/` down. Built once per publish from where the docs are
/// actually written, which `--output-dir` can move away from the
/// manifest's `[publishing].output_dir`.
#[derive(Debug, Clone)]
struct EditionLayout {
    /// The edition label of every release and the edge.
    label_by_ref: std::collections::BTreeMap<String, String>,
    /// Directories from the own page's version directory up to the site
    /// root: the docs' directory below the site, plus the version's own.
    climb: usize,
}

impl EditionLayout {
    /// Refuses docs landing outside `site`, at it, or under its `book/`,
    /// where the brand links could not reach the editions.
    fn new(
        site: &Path,
        output_dir: &Path,
        plan: &crate::editions::EditionPlan,
        refs: &[&str],
    ) -> Result<Self, PublishError> {
        let outside = || PublishError::OutputOutsideSite {
            output: output_dir.to_path_buf(),
            site: site.to_path_buf(),
        };
        let site_abs = absolute(site)?;
        let output_abs = absolute(output_dir)?;
        let site_parts = lexical_components(&site_abs);
        let output_parts = lexical_components(&output_abs);
        let below: &[std::path::Component<'_>] = output_parts
            .strip_prefix(site_parts.as_slice())
            .ok_or_else(outside)?;
        match below.first() {
            None => return Err(outside()),
            Some(first) if first.as_os_str().eq_ignore_ascii_case("book") => {
                return Err(outside());
            }
            Some(_) => {}
        }
        // The plan says which edition holds each ref, the same answer the
        // book's toolbar gets, so the two directions agree.
        let label_by_ref = refs
            .iter()
            .map(|r| {
                let edition = plan
                    .edition_of(r)
                    .expect("the plan was made from these refs");
                (r.to_string(), edition.id.clone())
            })
            .collect();
        Ok(EditionLayout {
            label_by_ref,
            climb: below.len() + 1,
        })
    }

    /// The brand link for the page of `version`, whose version directory
    /// sits `extra_segments` deeper than the own page's. `None` for a ref
    /// no edition holds.
    fn brand(&self, version: &str, extra_segments: usize) -> Option<String> {
        let label = self.label_by_ref.get(version)?;
        Some(format!(
            "{}book/{}/",
            "../".repeat(self.climb + extra_segments),
            crate::editions::encode_segment(label)
        ))
    }
}

/// `path` as an absolute path: itself, or under the current directory.
fn absolute(path: &Path) -> Result<PathBuf, PublishError> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()?.join(path))
}

impl CohortContext {
    /// The brand link for the page of `version`: its edition's book when
    /// editions are published, the site root otherwise.
    fn site_root_href_for(&self, version: &str) -> String {
        match &self.edition_brands {
            Some(brands) => brands
                .get(version)
                .expect("every built ref has an edition brand")
                .clone(),
            None => self.site_root_href.clone(),
        }
    }

    fn context_for(&self, viewing: &str) -> crate::html_writer::VersionContext {
        crate::html_writer::VersionContext {
            all_versions: self.all_versions.clone(),
            viewing: viewing.to_string(),
            current: self.current.clone(),
            edge: self.edge.clone(),
            url_pattern: self.url_pattern.clone(),
        }
    }
}

/// Run the HTML generator against a single extracted schema file with
/// the cohort's version context attached, so the rendered page gets
/// the dropdown + banner UX. Wraps the Reader/Writer pipeline so any
/// failure is surfaced as [`PublishError::GenerateFailed`] tagged with
/// the version that failed.
fn generate_html_for_version(
    version: &str,
    input: &Path,
    output: &Path,
    cohort: &CohortContext,
    instances: &[(&Path, &InstanceEntry)],
) -> Result<(), PublishError> {
    use crate::html_writer::HtmlWriter;
    use crate::io::{FormatRegistry, Writer};

    let registry = FormatRegistry::with_defaults();
    // Read + resolve local `imports:` through the model's loader, as
    // `generate`/`serve` do, so a published version renders the same merged
    // schema. Only the edge is held to rules added since a version was released.
    let loaded = if cohort.edge.as_deref() == Some(version) {
        crate::import_resolve::load_schema(input, &registry)
    } else {
        crate::import_resolve::load_released_schema(input, &registry)
    };
    let schema = crate::load::report(loaded, &format!("{version}: ")).map_err(|e| {
        PublishError::GenerateFailed {
            version: version.to_string(),
            message: e.to_string(),
        }
    })?;
    let mut writer = HtmlWriter::with_options(true)
        .with_version_context(cohort.context_for(version))
        .with_site_root_href(cohort.site_root_href_for(version))
        .with_instances_first(cohort.instances_first)
        .with_schema_sections(cohort.schema_sections)
        .with_page_links(cohort.page_links.clone());
    if let Some(site_title) = &cohort.site_title {
        writer = writer.with_site_title(site_title.clone());
    }
    // The file is read from the first path (a per-ref extraction lands in a
    // tempfile) while provenance shows the declared name.
    let mut loaded: Vec<(String, crate::instances::InstanceSet, &InstanceEntry)> = Vec::new();
    for (data_path, entry) in instances {
        let declared = entry.data.as_path();
        let content =
            std::fs::read_to_string(data_path).map_err(|e| PublishError::GenerateFailed {
                version: version.to_string(),
                message: format!("reading instance data {}: {e}", declared.display()),
            })?;
        let data: serde_norway::Value =
            serde_norway::from_str(&content).map_err(|e| PublishError::GenerateFailed {
                version: version.to_string(),
                message: format!("parsing instance data {}: {e}", declared.display()),
            })?;
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        // Same check as `generate --instances` and `validate --data`: a
        // curated A-box is published page content, so it gets the conformance
        // gate rather than only a reference-integrity look.
        for v in crate::validate::validate_instances(&schema, &set) {
            eprintln!("warning: {version}: {v}");
        }
        loaded.push((declared.display().to_string(), set, entry));
    }

    // `publish` already knows the full declared set, so the cross-dataset
    // check costs nothing to run here. Reported, not fatal: published pairs
    // routinely share records on purpose.
    let borrowed: Vec<(&str, &crate::instances::InstanceSet)> = loaded
        .iter()
        .map(|(label, set, _)| (label.as_str(), set))
        .collect();
    for c in crate::diagnostics::cross_dataset_iri_collisions(&schema, &borrowed) {
        eprintln!("note: {version}: {}", c.message());
    }
    for split in crate::diagnostics::cross_dataset_unintended_splits(&schema, &borrowed) {
        eprintln!("note: {version}: {}", split.message());
    }

    // Declaration order drives the selector; `default` decides which opens.
    for (declared, set, entry) in loaded {
        let mut dataset = crate::html_writer::InstanceDataset::new(entry.name.clone(), set);
        if let Some(name) = std::path::Path::new(&declared)
            .file_name()
            .and_then(|n| n.to_str())
        {
            dataset = dataset.with_provenance(name);
        }
        if entry.default {
            dataset = dataset.as_default();
        }
        writer = writer.with_instance_dataset(dataset);
    }
    if let Some(store) =
        crate::labels::open_default_store(&schema, false, &cohort.label_sources, false)
    {
        writer = writer.with_label_store(store);
    }
    writer
        .write(&schema, output)
        .map_err(|e| PublishError::GenerateFailed {
            version: version.to_string(),
            message: e.to_string(),
        })?;
    Ok(())
}

/// Recursive directory copy. `std::fs` only ships single-file copy;
/// the `current/` alias is a small tree so a hand-rolled walker is
/// fine. Errors propagate via `std::io::Error` → `PublishError::Io`.
pub(crate) fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dest = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

/// Translate a failure from spawning `git` into the right
/// [`PublishError`] variant: `ErrorKind::NotFound` means `git` isn't
/// installed (actionable hint), anything else is a generic IO error.
/// Extracted into its own function so `#[mutants::skip]` can suppress
/// the boundary check — there's no portable test for "is `git` on
/// PATH right now" without mutating the test runner's environment.
#[mutants::skip]
fn classify_git_spawn_error(e: std::io::Error) -> PublishError {
    if e.kind() == std::io::ErrorKind::NotFound {
        PublishError::GitNotFound
    } else {
        PublishError::Io(e)
    }
}

/// Run `git <args>` in `repo_root`, returning captured stdout on
/// success or a generic `io::Error` carrying stderr otherwise.
pub(crate) fn run_git_capture(repo_root: &Path, args: &[&str]) -> Result<String, std::io::Error> {
    run_git_capture_env(repo_root, &[], args)
}

/// `git -C dir`, run in the repository `dir` is in, whichever one the
/// caller's environment names.
fn git_in(dir: &Path) -> Command {
    let mut git = Command::new("git");
    crate::git_location::clear_git_location(&mut git);
    git.arg("-C").arg(dir);
    git
}

/// [`run_git_capture`] with environment variables set for the one
/// process, which is how a scratch index is handed to git.
pub(crate) fn run_git_capture_env(
    repo_root: &Path,
    envs: &[(&str, &std::ffi::OsStr)],
    args: &[&str],
) -> Result<String, std::io::Error> {
    let output = git_in(repo_root)
        .envs(envs.iter().copied())
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Set `[schema].version` to an exact value (parsed as semver). Returns
/// the previous version string. Preserves comments + key order.
pub fn set_version(path: &Path, new: &str) -> Result<String, PublishError> {
    use semver::Version;
    use toml_edit::DocumentMut;

    // Validate up-front so we don't write garbage.
    Version::parse(new).map_err(|_| PublishError::InvalidVersion {
        value: new.to_string(),
    })?;

    let content = std::fs::read_to_string(path)?;
    let mut doc: DocumentMut = content.parse()?;

    let old_str = doc
        .get("schema")
        .and_then(|s| s.get("version"))
        .and_then(|v| v.as_str())
        .ok_or(PublishError::MissingVersionField)?
        .to_string();

    doc["schema"]["version"] = toml_edit::value(new);
    std::fs::write(path, doc.to_string())?;

    Ok(old_str)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn parses_minimal_valid_publish_spec() {
        let toml = r#"
[schema]
name = "scimantic-schema"
version = "0.1.3"
linkml = "1.7.0"

[files]
main = "schema/scimantic.yaml"
"#;
        let cfg = toml.parse::<PublishConfig>().expect("should parse");
        assert_eq!(cfg.schema.name, "scimantic-schema");
        assert_eq!(cfg.schema.version, "0.1.3");
        assert_eq!(cfg.schema.linkml, "1.7.0");
        assert_eq!(cfg.files.main, PathBuf::from("schema/scimantic.yaml"));
        assert!(cfg.label_sources.is_empty());
    }

    #[test]
    fn parses_publish_spec_with_label_sources_section() {
        let toml = r#"
[schema]
name = "scimantic-schema"
version = "0.1.3"
linkml = "1.7.0"

[files]
main = "schema/scimantic.yaml"

[label_sources]
cco = "https://example.org/pinned/cco-v1.5.ttl"
"#;
        let cfg = toml.parse::<PublishConfig>().expect("should parse");
        assert_eq!(
            cfg.label_sources.get("cco").map(String::as_str),
            Some("https://example.org/pinned/cco-v1.5.ttl")
        );
    }

    #[test]
    fn errors_on_missing_required_field() {
        // No `linkml` in [schema].
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"

[files]
main = "x.yaml"
"#;
        let err = toml.parse::<PublishConfig>().expect_err("should reject");
        let msg = err.to_string();
        assert!(
            msg.contains("linkml") || msg.contains("missing"),
            "error should mention the missing field; got: {msg}"
        );
    }

    #[test]
    fn errors_on_invalid_toml() {
        let err = "not = valid = toml"
            .parse::<PublishConfig>()
            .expect_err("should reject");
        assert!(matches!(err, PublishError::Parse(_)));
    }

    #[test]
    fn errors_on_missing_files_section() {
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"
"#;
        let err = toml.parse::<PublishConfig>().expect_err("should reject");
        assert!(matches!(err, PublishError::Parse(_)));
    }

    #[test]
    fn from_path_reads_disk() {
        let mut tmp = tempfile::Builder::new()
            .suffix(".toml")
            .tempfile()
            .expect("temp file");
        use std::io::Write;
        tmp.write_all(
            br#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "x.yaml"
"#,
        )
        .expect("write");
        let cfg = PublishConfig::from_path(tmp.path()).expect("read");
        assert_eq!(cfg.schema.name, "x");
    }

    // ----- init_publish_file -----

    #[test]
    fn init_writes_a_round_trippable_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = init_publish_file(
            tmp.path(),
            "demo",
            "0.1.0",
            Path::new("schema.yaml"),
            "1.7.0",
            false,
        )
        .unwrap();
        assert_eq!(path, tmp.path().join(PUBLISH_FILENAME));
        let cfg = PublishConfig::from_path(&path).unwrap();
        assert_eq!(cfg.schema.name, "demo");
        assert_eq!(cfg.schema.version, "0.1.0");
        assert_eq!(cfg.schema.linkml, "1.7.0");
        assert_eq!(cfg.files.main, PathBuf::from("schema.yaml"));
    }

    #[test]
    fn init_refuses_to_clobber_existing_file() {
        let tmp = tempfile::tempdir().unwrap();
        init_publish_file(
            tmp.path(),
            "first",
            "0.1.0",
            Path::new("a.yaml"),
            "1.7.0",
            false,
        )
        .unwrap();
        let err = init_publish_file(
            tmp.path(),
            "second",
            "0.2.0",
            Path::new("b.yaml"),
            "1.7.0",
            false,
        )
        .unwrap_err();
        assert!(matches!(err, PublishError::AlreadyExists { .. }));

        // First file's contents must be unchanged.
        let cfg = PublishConfig::from_path(&tmp.path().join(PUBLISH_FILENAME)).unwrap();
        assert_eq!(cfg.schema.name, "first");
    }

    #[test]
    fn init_force_overwrites() {
        let tmp = tempfile::tempdir().unwrap();
        init_publish_file(
            tmp.path(),
            "first",
            "0.1.0",
            Path::new("a.yaml"),
            "1.7.0",
            false,
        )
        .unwrap();
        init_publish_file(
            tmp.path(),
            "second",
            "0.2.0",
            Path::new("b.yaml"),
            "1.7.0",
            true,
        )
        .unwrap();
        let cfg = PublishConfig::from_path(&tmp.path().join(PUBLISH_FILENAME)).unwrap();
        assert_eq!(cfg.schema.name, "second");
        assert_eq!(cfg.schema.version, "0.2.0");
    }

    // ----- bump_version / set_version -----

    fn pkg_with_version(dir: &std::path::Path, version: &str) -> std::path::PathBuf {
        init_publish_file(dir, "x", version, Path::new("schema.yaml"), "1.7.0", false).unwrap()
    }

    #[test]
    fn bump_patch_increments_z() {
        let tmp = tempfile::tempdir().unwrap();
        let path = pkg_with_version(tmp.path(), "0.1.3");
        let (old, new) = bump_version(&path, BumpLevel::Patch).unwrap();
        assert_eq!(old, "0.1.3");
        assert_eq!(new, "0.1.4");
        let cfg = PublishConfig::from_path(&path).unwrap();
        assert_eq!(cfg.schema.version, "0.1.4");
    }

    #[test]
    fn bump_minor_increments_y_and_resets_z() {
        let tmp = tempfile::tempdir().unwrap();
        let path = pkg_with_version(tmp.path(), "0.1.3");
        let (_, new) = bump_version(&path, BumpLevel::Minor).unwrap();
        assert_eq!(new, "0.2.0");
    }

    #[test]
    fn bump_major_from_pre_1_0_goes_to_1_0_0() {
        let tmp = tempfile::tempdir().unwrap();
        let path = pkg_with_version(tmp.path(), "0.5.7");
        let (_, new) = bump_version(&path, BumpLevel::Major).unwrap();
        assert_eq!(new, "1.0.0");
    }

    #[test]
    fn bump_drops_pre_release_suffix() {
        let tmp = tempfile::tempdir().unwrap();
        let path = pkg_with_version(tmp.path(), "0.2.0-rc1");
        let (_, new) = bump_version(&path, BumpLevel::Patch).unwrap();
        // 0.2.0-rc1 + patch → 0.2.1 (rc suffix dropped on bump).
        assert_eq!(new, "0.2.1");
    }

    #[test]
    fn bump_preserves_comments_and_other_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(PUBLISH_FILENAME);
        std::fs::write(
            &path,
            r#"# top-level comment
[schema]
name = "x"
# version comment
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"
"#,
        )
        .unwrap();
        bump_version(&path, BumpLevel::Minor).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("# top-level comment"));
        assert!(after.contains("# version comment"));
        assert!(after.contains(r#"version = "0.2.0""#));
        assert!(after.contains(r#"name = "x""#));
        assert!(after.contains(r#"linkml = "1.7.0""#));
    }

    #[test]
    fn bump_errors_when_version_field_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(PUBLISH_FILENAME);
        std::fs::write(
            &path,
            "[schema]\nname = \"x\"\nlinkml = \"1.7.0\"\n[files]\nmain = \"s.yaml\"\n",
        )
        .unwrap();
        let err = bump_version(&path, BumpLevel::Patch).unwrap_err();
        assert!(matches!(err, PublishError::MissingVersionField));
    }

    #[test]
    fn bump_errors_on_non_semver_version() {
        let tmp = tempfile::tempdir().unwrap();
        let path = pkg_with_version(tmp.path(), "not-a-version");
        let err = bump_version(&path, BumpLevel::Patch).unwrap_err();
        assert!(matches!(err, PublishError::InvalidVersion { .. }));
    }

    #[test]
    fn set_version_overrides_existing_value() {
        let tmp = tempfile::tempdir().unwrap();
        let path = pkg_with_version(tmp.path(), "0.1.0");
        let old = set_version(&path, "1.2.3").unwrap();
        assert_eq!(old, "0.1.0");
        let cfg = PublishConfig::from_path(&path).unwrap();
        assert_eq!(cfg.schema.version, "1.2.3");
    }

    #[test]
    fn set_version_rejects_invalid_semver() {
        let tmp = tempfile::tempdir().unwrap();
        let path = pkg_with_version(tmp.path(), "0.1.0");
        let err = set_version(&path, "not-semver").unwrap_err();
        assert!(matches!(err, PublishError::InvalidVersion { .. }));
        // File must be unchanged.
        let cfg = PublishConfig::from_path(&path).unwrap();
        assert_eq!(cfg.schema.version, "0.1.0");
    }

    // ----- [publishing] section -----

    #[test]
    fn parses_publish_spec_without_publishing_section() {
        // Absent `[publishing]` means single-version generation — the
        // pre-feature-11 behavior. Must continue to work.
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"
"#;
        let cfg: PublishConfig = toml.parse().expect("should parse");
        assert!(cfg.publishing.is_none());
    }

    #[test]
    fn parses_minimal_publishing_block_with_defaults() {
        // Minimal block: just `versions` + `current`. Optional fields
        // (`edge`, `url_pattern`, `output_dir`, `format`) come from
        // their serde defaults.
        let toml = r#"
[schema]
name = "x"
version = "0.2.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[publishing]
versions = ["v0.1.0", "v0.2.0"]
current = "v0.2.0"
"#;
        let cfg: PublishConfig = toml.parse().expect("should parse");
        let publishing = cfg.publishing.expect("publishing should be present");
        assert_eq!(
            publishing.versions.as_deref().unwrap(),
            ["v0.1.0", "v0.2.0"]
        );
        assert_eq!(publishing.current.as_deref(), Some("v0.2.0"));
        assert!(publishing.edge.is_none());
        assert_eq!(publishing.url_pattern, "../{version}/");
        assert_eq!(publishing.site_root_url, "../current/");
        assert_eq!(publishing.output_dir, PathBuf::from("site/schema"));
        assert_eq!(publishing.format, "html");
    }

    #[test]
    fn parses_full_publishing_block_with_overrides() {
        // Every optional field overridden. Round-trips through serde
        // without losing values.
        let toml = r#"
[schema]
name = "x"
version = "0.3.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[publishing]
versions = ["v0.1.0", "v0.2.0"]
edge = "main"
current = "main"
url_pattern = "/docs/{version}/"
site_root_url = "../../"
output_dir = "build/site"
format = "html"
"#;
        let cfg: PublishConfig = toml.parse().expect("should parse");
        let publishing = cfg.publishing.expect("publishing should be present");
        assert_eq!(publishing.edge.as_deref(), Some("main"));
        assert_eq!(publishing.current.as_deref(), Some("main"));
        assert_eq!(publishing.url_pattern, "/docs/{version}/");
        assert_eq!(publishing.site_root_url, "../../");
        assert_eq!(publishing.output_dir, PathBuf::from("build/site"));
    }

    #[test]
    fn accepts_current_matching_edge_even_when_not_in_versions() {
        // The validation rule: `current` is OK if it matches `edge`,
        // even when not listed in `versions`. Useful for "publish only
        // edge" setups.
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[publishing]
versions = []
edge = "main"
current = "main"
"#;
        toml.parse::<PublishConfig>().expect("should parse");
    }

    #[test]
    fn rejects_current_not_in_versions_and_not_equal_edge() {
        // `current = "v9.9.9"` is neither in `versions` nor `== edge`.
        // Parse must fail at parse time with InvalidCurrent.
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[publishing]
versions = ["v0.1.0", "v0.2.0"]
edge = "main"
current = "v9.9.9"
"#;
        let err = toml
            .parse::<PublishConfig>()
            .expect_err("should reject invalid current");
        assert!(
            matches!(err, PublishError::InvalidCurrent { ref current, .. } if current == "v9.9.9"),
            "expected InvalidCurrent with current=v9.9.9; got {err:?}"
        );
        // Error message should be actionable — name the offending field
        // and what it can be.
        let msg = err.to_string();
        assert!(msg.contains("current"));
        assert!(msg.contains("v9.9.9"));
        assert!(msg.contains("versions"));

        let bad_layout = toml.replace(
            "current = \"v9.9.9\"",
            "current = \"v0.1.0\"\nlayout = \"sideways\"",
        );
        let text = bad_layout
            .parse::<PublishConfig>()
            .expect_err("should reject an unknown layout")
            .to_string();
        assert!(
            text.contains("sideways")
                && text.contains("schema-first")
                && text.contains("instances-first"),
            "the error names the offending and accepted layout values; got: {text}"
        );
    }

    #[test]
    fn parses_publish_spec_without_book_link_section() {
        // `[book_link]` is opt-in: a spec without it must load, with no
        // book-link config present.
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"
"#;
        let cfg: PublishConfig = toml.parse().expect("a spec without [book_link] must load");
        assert!(cfg.book_link.is_none());
    }

    #[test]
    fn parses_empty_book_link_with_documented_defaults() {
        // A bare `[book_link]` header takes every documented default:
        // disabled, schema docs at `schema/current/`, generic label.
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[book_link]
"#;
        let cfg: PublishConfig = toml.parse().expect("should parse");
        let book_link = cfg.book_link.expect("book_link should be present");
        assert!(!book_link.enabled(), "enabled must default to false");
        let entry = &book_link.entries()[0];
        assert_eq!(entry.schema_path, "schema/current/");
        assert_eq!(entry.label, "Schema reference");
    }

    /// A book fronting several schemas writes `[[book_link]]`. Each entry
    /// carries its own target and label, in declaration order.
    #[test]
    fn parses_book_link_as_a_list_of_entries() {
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[[book_link]]
schema_path = "schema/current/"
label = "Wine schema"

[[book_link]]
schema_path = "schema/cqa/current/"
label = "CQ&A contract"
"#;
        let cfg: PublishConfig = toml.parse().expect("the list form must parse");
        let links = cfg.book_link.expect("book_link should be present");
        let entries = links.entries();
        assert_eq!(
            entries.len(),
            2,
            "both entries should survive; got {entries:?}"
        );
        assert_eq!(entries[0].schema_path, "schema/current/");
        assert_eq!(entries[0].label, "Wine schema");
        assert_eq!(entries[1].schema_path, "schema/cqa/current/");
        assert_eq!(entries[1].label, "CQ&A contract");
        assert!(links.enabled(), "writing entries is itself the opt-in");
    }

    /// The table form is what every existing book writes. It must keep
    /// producing exactly one entry, with today's defaults.
    #[test]
    fn the_table_form_still_yields_a_single_entry() {
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[book_link]
enabled = true
"#;
        let cfg: PublishConfig = toml.parse().expect("should parse");
        let links = cfg.book_link.expect("book_link should be present");
        assert!(links.enabled());
        let entries = links.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].schema_path, "schema/current/");
        assert_eq!(entries[0].label, "Schema reference");
    }

    /// `enabled = false` is the off switch in the table form, and an empty
    /// list is the same as no section at all.
    #[test]
    fn book_link_is_off_when_disabled_or_empty() {
        // `book_link` must sit at the top level. Appending a bare key after
        // a `[table]` header would silently land inside that table.
        let base = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"
"#;
        let disabled: PublishConfig = format!("{base}\n[book_link]\nenabled = false\n")
            .parse()
            .expect("should parse");
        assert!(!disabled.book_link.expect("present").enabled());

        let empty: PublishConfig = r#"
book_link = []

[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"
"#
        .parse()
        .expect("an empty list should parse");
        let links = empty.book_link.expect("present");
        assert!(!links.enabled(), "an empty list means the feature is off");
        assert!(links.entries().is_empty());
    }

    /// A typo in a list entry must fail loudly. A silently dropped button
    /// is the failure this rejects — the author sees a missing link and no
    /// reason for it.
    #[test]
    fn rejects_a_list_entry_with_an_unknown_key() {
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[[book_link]]
schema_path = "schema/current/"
labl = "typo"
"#;
        let err = toml
            .parse::<PublishConfig>()
            .expect_err("an unknown key in a list entry must be rejected");
        assert!(
            format!("{err}").contains("labl"),
            "the error should name the offending key; got: {err}"
        );
    }

    #[test]
    fn parses_full_book_link_with_overrides() {
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[book_link]
enabled = true
schema_path = "docs/schema/"
label = "Data model"
"#;
        let cfg: PublishConfig = toml.parse().expect("should parse");
        let book_link = cfg.book_link.expect("book_link should be present");
        assert!(book_link.enabled());
        let entry = &book_link.entries()[0];
        assert_eq!(entry.schema_path, "docs/schema/");
        assert_eq!(entry.label, "Data model");
    }

    #[test]
    fn rejects_book_link_with_unknown_key() {
        // A typo'd key must fail loudly (naming the offending key), not
        // silently drop the setting the user thought they configured.
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[book_link]
lable = "Data model"
"#;
        let err = toml
            .parse::<PublishConfig>()
            .expect_err("an unknown [book_link] key must be rejected");
        assert!(
            err.to_string().contains("lable"),
            "error should name the offending key; got: {err}"
        );
    }

    #[test]
    fn rejects_book_link_with_wrong_value_type() {
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[book_link]
enabled = "yes"
"#;
        let err = toml
            .parse::<PublishConfig>()
            .expect_err("a non-boolean `enabled` must be rejected");
        assert!(
            err.to_string().contains("enabled"),
            "error should name the offending field; got: {err}"
        );
    }

    #[test]
    fn rejects_current_when_versions_empty_and_no_edge() {
        // Empty versions + no edge means there's nothing `current` could
        // legitimately match. Reject rather than silently produce an
        // unusable manifest.
        let toml = r#"
[schema]
name = "x"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[publishing]
versions = []
current = "v0.1.0"
"#;
        let err = toml
            .parse::<PublishConfig>()
            .expect_err("should reject when current has nothing to match");
        assert!(matches!(err, PublishError::InvalidCurrent { .. }));
    }

    /// A publish spec whose `[publishing]` body is `publishing`.
    fn spec_with_publishing(publishing: &str) -> String {
        format!(
            "[schema]\nname = \"x\"\nversion = \"0.1.0\"\nlinkml = \"1.7.0\"\n\
             [files]\nmain = \"schema.yaml\"\n\
             [publishing]\n{publishing}\n"
        )
    }

    fn publishing_block(body: &str) -> PublishingConfig {
        spec_with_publishing(body)
            .parse::<PublishConfig>()
            .expect("spec should parse")
            .publishing
            .expect("publishing should be present")
    }

    #[test]
    fn a_publishing_block_may_leave_versions_and_current_to_the_tags() {
        let cfg: PublishConfig = spec_with_publishing("edge = \"main\"")
            .parse()
            .expect("versions and current may both be omitted");
        let publishing = cfg.publishing.as_ref().unwrap();
        assert_eq!(publishing.versions, None);
        assert_eq!(publishing.current, None);
        assert!(
            matches!(publishing.releases(), Err(PublishError::ReleasesUnresolved)),
            "a list left to the tags is unresolved until they are read"
        );

        // The manifest round-trips without the fields being invented, so
        // a command that rewrites it keeps them derived.
        let written = toml::to_string(&cfg).unwrap();
        assert!(!written.contains("\nversions ="), "{written}");
        assert!(!written.contains("\ncurrent ="), "{written}");
    }

    #[test]
    fn a_current_with_versions_omitted_is_judged_once_the_tags_are_read() {
        // Which versions exist is unknown until the repo is read, so the
        // parse accepts the value and `resolve_releases` judges it.
        let publishing = publishing_block("current = \"v9.9.9\"");
        let repo = make_versioned_fixture_repo();

        let err = publishing.resolve_releases(repo.path()).unwrap_err();

        assert!(
            matches!(err, PublishError::InvalidCurrent { ref current, ref versions, .. }
                if current == "v9.9.9" && versions == &["v0.1.0", "v0.2.0"]),
            "{err:?}"
        );
    }

    /// One `[[editions.edition]]` table.
    pub(crate) fn edition_toml(id: &str, book: &str, from: &str) -> String {
        format!("[[editions.edition]]\nid = \"{id}\"\nbook = \"{book}\"\nfrom = \"{from}\"\n")
    }

    /// One edition, `1`, reading `book/` from `v0.1.0`.
    const ONE_EDITION: &str =
        "[[editions.edition]]\nid = \"1\"\nbook = \"book\"\nfrom = \"v0.1.0\"\n";

    /// A publish spec with `[publishing]`, the given `[editions]` keys,
    /// and then the editions `declared`.
    pub(crate) fn spec_declaring(publishing: &str, keys: &str, declared: &str) -> String {
        format!(
            "[schema]\nname = \"x\"\nversion = \"0.1.1\"\nlinkml = \"1.7.0\"\n\
             [files]\nmain = \"schema.yaml\"\n\
             [publishing]\n{publishing}\n\
             [editions]\n{keys}\n{declared}"
        )
    }

    /// [`spec_declaring`] with [`ONE_EDITION`].
    fn spec_with_editions(publishing: &str, keys: &str) -> String {
        spec_declaring(publishing, keys, ONE_EDITION)
    }

    #[test]
    fn a_declared_edition_takes_the_documented_defaults() {
        let cfg: PublishConfig = spec_with_editions(
            "versions = [\"v0.1.0\", \"v0.1.1\"]\nedge = \"main\"\ncurrent = \"v0.1.1\"",
            "",
        )
        .parse()
        .expect("should parse");

        let editions = cfg.editions.expect("[editions] should be present");
        assert_eq!(editions.output_dir, PathBuf::from("site"));
        assert!(
            editions.toolchain.is_empty(),
            "got {:?}",
            editions.toolchain
        );
        assert_eq!(
            editions.editions,
            vec![DeclaredEdition {
                id: "1".to_string(),
                name: None,
                book: PathBuf::from("book"),
                from: "v0.1.0".to_string(),
                authoring: false,
            }]
        );
    }

    #[test]
    fn editions_without_publishing_are_refused() {
        let toml = format!(
            "[schema]\nname = \"x\"\nversion = \"0.1.0\"\nlinkml = \"1.7.0\"\n\
             [files]\nmain = \"schema.yaml\"\n[editions]\n{ONE_EDITION}"
        );
        let err = toml.parse::<PublishConfig>().unwrap_err();

        assert!(
            matches!(err, PublishError::EditionsWithoutPublishing),
            "expected EditionsWithoutPublishing, got {err:?}"
        );
    }

    #[test]
    fn editions_without_an_edge_to_build_from_are_refused() {
        let err = spec_with_editions("versions = [\"v0.1.0\"]\ncurrent = \"v0.1.0\"", "")
            .parse::<PublishConfig>()
            .unwrap_err();

        assert!(
            matches!(err, PublishError::EditionsWithoutEdge),
            "expected EditionsWithoutEdge, got {err:?}"
        );
    }

    /// A spec written for one book per release line has an `[editions]`
    /// with no edition and, often, no edge; the error names what to add
    /// before it mentions anything else.
    #[test]
    fn an_editions_section_declaring_no_edition_is_refused_naming_the_table_to_add() {
        let err = spec_declaring(
            "versions = [\"v0.1.0\"]\ncurrent = \"v0.1.0\"",
            "output_dir = \"site\"",
            "",
        )
        .parse::<PublishConfig>()
        .unwrap_err();

        assert!(
            matches!(err, PublishError::NoEditionDeclared),
            "expected NoEditionDeclared, got {err:?}"
        );
        assert!(err.to_string().contains("[[editions.edition]]"), "{err}");
    }

    #[test]
    fn a_release_list_that_cannot_form_editions_is_refused_at_parse() {
        let err = spec_with_editions(
            "versions = [\"v0.1.0\", \"nightly\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"",
            "",
        )
        .parse::<PublishConfig>()
        .unwrap_err();

        match err {
            PublishError::EditionVersionNotSemver { version } => assert_eq!(version, "nightly"),
            other => panic!("expected EditionVersionNotSemver, got {other:?}"),
        }
    }

    /// With the release list left to the tags, no edition holds a release
    /// at parse time; only the declarations themselves are checked then.
    #[test]
    fn editions_over_a_release_list_left_to_the_tags_parse() {
        let two = format!("{ONE_EDITION}{}", edition_toml("2", "book2", "v0.3.0"));
        spec_declaring("edge = \"main\"", "", &two)
            .parse::<PublishConfig>()
            .expect("which edition covers which release is known once the tags are read");

        let twice = format!("{ONE_EDITION}{ONE_EDITION}");
        let err = spec_declaring("edge = \"main\"", "", &twice)
            .parse::<PublishConfig>()
            .unwrap_err();
        assert!(
            matches!(err, PublishError::EditionsShare { .. }),
            "the declarations are still checked; got {err:?}"
        );
    }

    #[test]
    fn a_release_older_than_every_edition_is_refused_at_parse() {
        let err = spec_with_editions(
            "versions = [\"v0.0.1\", \"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"",
            "",
        )
        .parse::<PublishConfig>()
        .unwrap_err();

        assert!(
            matches!(&err, PublishError::ReleaseBeforeFirstEdition { version, .. } if version == "v0.0.1"),
            "expected ReleaseBeforeFirstEdition, got {err:?}"
        );
    }

    /// Without `[editions]`, a version label need not be semver: schema
    /// docs alone never ask which edition a version belongs to.
    #[test]
    fn a_non_semver_version_is_fine_without_editions() {
        let toml = "[schema]\nname = \"x\"\nversion = \"0.1.0\"\nlinkml = \"1.7.0\"\n\
                    [files]\nmain = \"schema.yaml\"\n\
                    [publishing]\nversions = [\"nightly\"]\ncurrent = \"nightly\"\n";

        toml.parse::<PublishConfig>()
            .expect("schema-only publishing should accept any version label");
    }

    #[test]
    fn schema_docs_must_land_inside_the_site_and_outside_its_book_dir() {
        for (schema_dir, site_dir, accepted) in [
            ("site/schema", "site", true),
            ("./site/schema/", "site", true),
            ("site/nested/schema", "site", true),
            ("site/x/../schema", "site", true),
            ("../site/schema", "../site", true),
            ("schema", "site", false),
            ("site", "site", false),
            ("site/book/schema", "site", false),
            ("site/Book/schema", "site", false),
            ("sitex/schema", "site", false),
            ("site/../schema", "site", false),
            ("site/book/../../x", "site", false),
            ("../site/schema", "site", false),
            ("schema", ".", true),
            ("../schema", ".", false),
        ] {
            let result = spec_declaring(
                &format!(
                    "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"\noutput_dir = \"{schema_dir}\""
                ),
                &format!("output_dir = \"{site_dir}\""),
                &edition_toml("1", "../book", "v0.1.0"),
            )
            .parse::<PublishConfig>();

            match (accepted, result) {
                (true, Ok(_)) => {}
                (false, Err(PublishError::SchemaOutsideSite { schema, site })) => {
                    assert_eq!(schema, PathBuf::from(schema_dir));
                    assert_eq!(site, PathBuf::from(site_dir));
                }
                (accepted, other) => panic!(
                    "schema `{schema_dir}` in site `{site_dir}`: expected accepted = {accepted}, got {other:?}"
                ),
            }
        }
    }

    /// The editions build replaces `<output_dir>/book/` and writes the
    /// current edition over `<output_dir>/`, so a book source in there
    /// would be deleted.
    #[test]
    fn every_editions_book_must_lie_outside_the_site_root() {
        for (book, site, accepted) in [
            ("book", "site", true),
            ("../book", "site", true),
            ("../book", ".", true),
            ("book", "book/build", true),
            ("docs/book", "docs", false),
            ("docs/./book", "docs", false),
            ("book", ".", false),
            ("docs", "docs", false),
        ] {
            let declared =
                edition_toml("1", "../first", "v0.1.0") + &edition_toml("2", book, "v0.2.0");
            let result = spec_declaring(
                &format!(
                    "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"\noutput_dir = \"{site}/schema\""
                ),
                &format!("output_dir = \"{site}\""),
                &declared,
            )
            .parse::<PublishConfig>();

            match (accepted, result) {
                (true, Ok(_)) => {}
                (
                    false,
                    Err(PublishError::BookInsideSite {
                        edition,
                        book: got,
                        site: got_site,
                    }),
                ) => {
                    assert_eq!(edition, "2");
                    assert_eq!(got, PathBuf::from(book));
                    assert_eq!(got_site, PathBuf::from(site));
                }
                (accepted, other) => panic!(
                    "book `{book}` in site `{site}`: expected accepted = {accepted}, got {other:?}"
                ),
            }
        }
    }

    #[test]
    fn one_toolchain_parses_for_every_edition_and_refuses_an_unknown_key() {
        let releases = "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"";
        let cfg: PublishConfig = spec_with_editions(
            releases,
            "[editions.toolchain]\nmdbook = \"0.5.2\"\n\
             [[editions.toolchain.plugin]]\nname = \"mdbook-listings\"\nversion = \"0.2.2\"\ninstall = [\"install\"]\n",
        )
        .parse()
        .expect("should parse");
        let pins = cfg.editions.unwrap().toolchain;
        assert_eq!(pins.mdbook.as_deref(), Some("0.5.2"));
        assert_eq!(pins.plugins[0].name, "mdbook-listings");
        assert_eq!(pins.plugins[0].install, vec!["install"]);

        // A toolchain keyed by tag, the old form, is an unknown key.
        for key in ["mdbok", "v0.1.0"] {
            let err = spec_with_editions(
                releases,
                &format!("[editions.toolchain]\n\"{key}\" = \"0.5.2\"\n"),
            )
            .parse::<PublishConfig>()
            .unwrap_err();
            assert!(
                matches!(err, PublishError::Parse(_)) && err.to_string().contains(key),
                "expected a parse error naming `{key}`; got {err}"
            );
        }
    }

    #[test]
    fn a_pin_that_cannot_be_installed_as_written_is_refused_naming_the_tool() {
        let err = spec_with_editions(
            "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"",
            "[editions.toolchain]\n[[editions.toolchain.plugin]]\nname = \"mdbook-x\"\ngit = \"https://example.com/r\"\n",
        )
        .parse::<PublishConfig>()
        .unwrap_err();

        match err {
            PublishError::ToolchainPin { tool, conflict } => assert_eq!(
                (tool.as_str(), conflict),
                (
                    "mdbook-x",
                    crate::editions::PinConflict::GitWithoutRevOrBranch
                )
            ),
            other => panic!("expected ToolchainPin, got {other:?}"),
        }
    }

    /// Every edition builds from the edge, so a plugin may follow a
    /// branch as readily as a version or a commit.
    #[test]
    fn a_plugin_may_be_pinned_to_a_version_a_commit_or_a_branch() {
        let git = "git = \"https://example.com/r\"";
        for pin in [
            "version = \"1.0.0\"".to_string(),
            format!("{git}\nrev = \"0123456789abcdef0123456789abcdef01234567\""),
            format!("{git}\nbranch = \"main\""),
            format!("{git}\nrev = \"v1.0\""),
            String::new(),
        ] {
            spec_with_editions(
                "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"",
                &format!(
                    "[editions.toolchain]\nmdbook = \"0.5.2\"\n[[editions.toolchain.plugin]]\nname = \"mdbook-x\"\n{pin}\n"
                ),
            )
            .parse::<PublishConfig>()
            .unwrap_or_else(|e| panic!("pin:\n{pin}\nshould parse; got {e}"));
        }
    }

    /// With editions the brand goes to a version's edition, so a
    /// configured `site_root_url` would be silently ignored; it is refused
    /// instead, and the default passes.
    #[test]
    fn site_root_url_is_refused_alongside_editions() {
        let err = spec_with_editions(
            "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"\nsite_root_url = \"../../\"",
            "",
        )
        .parse::<PublishConfig>()
        .unwrap_err();
        match err {
            PublishError::SiteRootUrlWithEditions { value } => assert_eq!(value, "../../"),
            other => panic!("expected SiteRootUrlWithEditions, got {other:?}"),
        }

        spec_with_editions(
            "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"\nsite_root_url = \"../current/\"",
            "",
        )
        .parse::<PublishConfig>()
        .expect("the default, spelled out, is not a setting");
    }

    /// A single `book` for every edition among them: each edition names
    /// its own.
    #[test]
    fn an_unknown_key_in_editions_or_an_edition_is_refused_by_name() {
        let releases = "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"";
        for (keys, declared, key) in [
            ("book = \"book\"", ONE_EDITION.to_string(), "book"),
            ("book_dir = \"book\"", ONE_EDITION.to_string(), "book_dir"),
            ("", format!("{ONE_EDITION}starts = \"v0.1.0\"\n"), "starts"),
        ] {
            let err = spec_declaring(releases, keys, &declared)
                .parse::<PublishConfig>()
                .unwrap_err();

            assert!(
                matches!(err, PublishError::Parse(_))
                    && err.to_string().contains(&format!("`{key}`")),
                "expected a parse error naming `{key}`; got {err}"
            );
        }
    }

    #[test]
    fn init_writes_stable_key_order() {
        // The key order is part of the user-facing layout — schema fields
        // before files, name/version/linkml in that order. We exercise this
        // by checking the line layout rather than the parsed form.
        let tmp = tempfile::tempdir().unwrap();
        let path = init_publish_file(
            tmp.path(),
            "x",
            "0.1.0",
            Path::new("x.yaml"),
            "1.7.0",
            false,
        )
        .unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        let schema_pos = body.find("[schema]").unwrap();
        let name_pos = body.find("name").unwrap();
        let version_pos = body.find("version").unwrap();
        let linkml_pos = body.find("linkml").unwrap();
        let files_pos = body.find("[files]").unwrap();
        assert!(
            schema_pos < name_pos
                && name_pos < version_pos
                && version_pos < linkml_pos
                && linkml_pos < files_pos
        );
    }

    // ----- resolve_refs / extract_main_at_ref -----

    /// Two committed tags and a `main` beyond them, so HEAD differs from
    /// any tag. Each commit rewrites `schema.yaml` with a per-version
    /// marker line so extraction can be verified byte-exactly.
    fn make_versioned_fixture_repo() -> tempfile::TempDir {
        repo_of(&[
            (Some("v0.1.0"), vec![("schema.yaml", "version: v0.1.0\n")]),
            (Some("v0.2.0"), vec![("schema.yaml", "version: v0.2.0\n")]),
            (None, vec![("schema.yaml", "version: 0.3.0-dev\n")]),
        ])
    }

    /// A git hook exports the repository it runs for, and panschema's git
    /// must find its repository from the directory it is run in. The two
    /// configuration variables stay: they carry a credential or a proxy
    /// that fetching a pinned plugin needs.
    #[test]
    fn git_runs_without_the_variables_that_name_a_repository_and_keeps_its_configuration() {
        let git = git_in(Path::new("sub"));

        let removed: Vec<&str> = git
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_str().unwrap())
            .collect();
        assert_eq!(
            removed,
            [
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                "GIT_COMMON_DIR",
                "GIT_CONFIG",
                "GIT_DIR",
                "GIT_GRAFT_FILE",
                "GIT_IMPLICIT_WORK_TREE",
                "GIT_INDEX_FILE",
                "GIT_INTERNAL_SUPER_PREFIX",
                "GIT_NO_REPLACE_OBJECTS",
                "GIT_OBJECT_DIRECTORY",
                "GIT_PREFIX",
                "GIT_REPLACE_REF_BASE",
                "GIT_SHALLOW_FILE",
                "GIT_WORK_TREE",
            ],
            "every variable `git rev-parse --local-env-vars` lists, less GIT_CONFIG_COUNT and GIT_CONFIG_PARAMETERS"
        );
        assert_eq!(git.get_args().collect::<Vec<_>>(), ["-C", "sub"]);
    }

    /// An empty repo on `main` with its own identity, so commits never
    /// depend on the runner's git config.
    pub(crate) fn init_repo() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path();
        run(path, &["init", "--initial-branch=main", "--quiet"]);
        let mut config = std::fs::OpenOptions::new()
            .append(true)
            .open(path.join(".git/config"))
            .unwrap();
        config
            .write_all(
                b"[user]\n\temail = test@example.com\n\tname = Test\n[commit]\n\tgpgsign = false\n",
            )
            .unwrap();
        tmp
    }

    pub(crate) fn run(cwd: &std::path::Path, args: &[&str]) {
        let status = git_in(cwd)
            .args(args)
            .status()
            .expect("git available on PATH");
        assert!(status.success(), "git {args:?} failed");
    }

    /// Leave the repo the way a CI checkout of a tag leaves it: HEAD
    /// detached at `v0.2.0`, no local `main`, and the branch reachable
    /// only as the remote-tracking ref `origin/main`.
    fn detach_at_tag_keeping_main_remote_only(path: &std::path::Path) {
        run(
            path,
            &["update-ref", "refs/remotes/origin/main", "refs/heads/main"],
        );
        run(path, &["checkout", "--detach", "v0.2.0", "--quiet"]);
        run(path, &["branch", "-D", "main", "--quiet"]);
    }

    fn commit_of(path: &std::path::Path, spelling: &str) -> String {
        run_git_capture(path, &["rev-parse", spelling])
            .unwrap()
            .trim()
            .to_string()
    }

    // ----- resolve_releases -----

    /// The settled list of a resolved configuration.
    fn releases_of(publishing: &PublishingConfig) -> (Vec<&str>, &str) {
        let (versions, current) = publishing.releases().expect("resolved");
        (versions.iter().map(String::as_str).collect(), current)
    }

    #[test]
    fn a_release_list_is_unresolved_until_both_fields_are_settled() {
        for body in [
            "edge = \"main\"",
            "current = \"main\"\nedge = \"main\"",
            "versions = [\"v0.1.0\"]",
        ] {
            let publishing = publishing_block(body);
            assert!(
                matches!(publishing.releases(), Err(PublishError::ReleasesUnresolved)),
                "body {body:?}"
            );
        }
        let settled = publishing_block("versions = [\"v0.1.0\"]\ncurrent = \"v0.1.0\"");
        assert_eq!(releases_of(&settled), (vec!["v0.1.0"], "v0.1.0"));
    }

    #[test]
    fn versions_left_out_are_every_semver_v_tag_in_release_order() {
        let repo = make_versioned_fixture_repo();
        // Tagged out of order, with a pre-release and tags that are not
        // versions: a bare major, a name, and semver with no prefix.
        for tag in ["v0.3.0-rc.1", "v0.1.1", "v1", "docs-2024", "2.0.0"] {
            run(repo.path(), &["tag", tag]);
        }

        let resolved = publishing_block("edge = \"main\"")
            .resolve_releases(repo.path())
            .unwrap();

        assert_eq!(
            releases_of(&resolved),
            (vec!["v0.1.0", "v0.1.1", "v0.2.0", "v0.3.0-rc.1"], "v0.2.0"),
            "the newest release stands as current, never a pre-release"
        );
        assert_eq!(resolved.edge.as_deref(), Some("main"));
    }

    #[test]
    fn an_upper_case_prefix_is_read_like_a_lower_case_one() {
        let repo = make_versioned_fixture_repo();
        run(repo.path(), &["tag", "V0.4.0"]);

        let resolved = publishing_block("").resolve_releases(repo.path()).unwrap();

        assert_eq!(
            releases_of(&resolved),
            (vec!["v0.1.0", "v0.2.0", "V0.4.0"], "V0.4.0")
        );
    }

    #[test]
    fn an_explicit_release_list_wins_over_the_tags() {
        let repo = make_versioned_fixture_repo();

        let resolved = publishing_block("versions = [\"v0.1.0\"]")
            .resolve_releases(repo.path())
            .unwrap();

        assert_eq!(
            releases_of(&resolved),
            (vec!["v0.1.0"], "v0.1.0"),
            "current defaults to the newest release of the list as given"
        );
    }

    #[test]
    fn an_explicit_current_may_lag_the_newest_tag() {
        let repo = make_versioned_fixture_repo();

        let resolved = publishing_block("current = \"v0.1.0\"")
            .resolve_releases(repo.path())
            .unwrap();

        assert_eq!(releases_of(&resolved), (vec!["v0.1.0", "v0.2.0"], "v0.1.0"));
    }

    #[test]
    fn a_fully_explicit_release_list_needs_no_repository() {
        let not_a_repo = tempfile::tempdir().unwrap();

        let resolved = publishing_block("versions = [\"v0.1.0\"]\ncurrent = \"v0.1.0\"")
            .resolve_releases(not_a_repo.path())
            .unwrap();

        assert_eq!(releases_of(&resolved), (vec!["v0.1.0"], "v0.1.0"));
    }

    #[test]
    fn with_only_pre_release_tags_current_defaults_to_the_edge_or_is_refused() {
        let repo = repo_of(&[(
            Some("v0.1.0-rc.1"),
            vec![("schema.yaml", "version: 0.1.0-rc.1\n")],
        )]);

        let with_edge = publishing_block("edge = \"main\"")
            .resolve_releases(repo.path())
            .unwrap();
        assert_eq!(releases_of(&with_edge), (vec!["v0.1.0-rc.1"], "main"));

        let err = publishing_block("")
            .resolve_releases(repo.path())
            .unwrap_err();
        assert!(
            matches!(err, PublishError::NoDefaultCurrent { ref versions, derived: true }
                if versions == &["v0.1.0-rc.1"]),
            "{err:?}"
        );
    }

    #[test]
    fn no_default_current_says_what_the_listed_versions_hold() {
        let not_a_repo = tempfile::tempdir().unwrap();
        for (body, reason) in [
            ("versions = []", "[publishing].versions is empty"),
            ("versions = [\"release-2024\"]", "not semver"),
        ] {
            let err = publishing_block(body)
                .resolve_releases(not_a_repo.path())
                .unwrap_err();
            assert!(
                matches!(err, PublishError::NoDefaultCurrent { derived: false, .. }),
                "body {body:?}: {err:?}"
            );
            assert!(err.to_string().contains(reason), "body {body:?}: {err}");
        }
    }

    #[test]
    fn a_shallow_clone_cannot_supply_the_release_list() {
        let origin = make_versioned_fixture_repo();
        let tmp = tempfile::tempdir().unwrap();
        // The `file://` form, since git ignores `--depth` for a plain path.
        let url = format!(
            "file:///{}",
            origin
                .path()
                .display()
                .to_string()
                .replace('\\', "/")
                .trim_start_matches('/')
        );
        run(
            tmp.path(),
            &["clone", "--depth", "1", "--quiet", &url, "shallow"],
        );
        let shallow = tmp.path().join("shallow");

        let err = publishing_block("edge = \"main\"")
            .resolve_releases(&shallow)
            .unwrap_err();

        assert!(
            matches!(err, PublishError::ShallowRepository { ref repo_root } if repo_root == &shallow),
            "{err:?}"
        );
        assert!(
            publishing_block("versions = [\"v0.2.0\"]")
                .resolve_releases(&shallow)
                .is_ok(),
            "a listed release list is not read from the clone"
        );
    }

    #[test]
    fn a_repository_whose_tags_cannot_be_listed_is_reported() {
        let not_a_repo = tempfile::tempdir().unwrap();

        let err = publishing_block("")
            .resolve_releases(not_a_repo.path())
            .unwrap_err();

        assert!(
            matches!(err, PublishError::TagsUnreadable { ref repo_root, .. }
                if repo_root == not_a_repo.path()),
            "{err:?}"
        );
    }

    #[test]
    fn tags_error_tells_a_missing_git_apart() {
        let root = Path::new("/repo");

        let missing = tags_error(root, std::io::Error::from(std::io::ErrorKind::NotFound));
        assert!(matches!(missing, PublishError::GitNotFound), "{missing:?}");

        let failed = tags_error(root, std::io::Error::other("fatal: not a git repository"));
        assert!(
            matches!(failed, PublishError::TagsUnreadable { ref repo_root, ref message }
                if repo_root == root && message.contains("not a git repository")),
            "{failed:?}"
        );
    }

    #[test]
    fn resolve_refs_falls_back_to_the_remote_tracking_branch() {
        let repo = make_versioned_fixture_repo();
        detach_at_tag_keeping_main_remote_only(repo.path());

        let resolved = resolve_refs(repo.path(), &["v0.1.0", "main"])
            .expect("a branch present only as <remote>/<branch> resolves");

        assert_eq!(resolved["main"], commit_of(repo.path(), "origin/main"));
        assert_ne!(resolved["v0.1.0"], resolved["main"]);
    }

    #[test]
    fn resolve_refs_prefers_a_local_ref_over_a_divergent_remote_one() {
        let repo = make_versioned_fixture_repo();
        // origin/main lags local main by one commit, as after a fetch
        // that predates the latest local work.
        run(
            repo.path(),
            &["update-ref", "refs/remotes/origin/main", "v0.2.0"],
        );

        let resolved = resolve_refs(repo.path(), &["main"]).expect("local main resolves");

        assert_eq!(resolved["main"], commit_of(repo.path(), "main"));
        assert_ne!(resolved["main"], commit_of(repo.path(), "origin/main"));
    }

    #[test]
    fn resolve_refs_refuses_a_name_two_remotes_carry() {
        let repo = make_versioned_fixture_repo();
        detach_at_tag_keeping_main_remote_only(repo.path());
        run(
            repo.path(),
            &["update-ref", "refs/remotes/upstream/main", "v0.1.0"],
        );

        let err = resolve_refs(repo.path(), &["main"]).expect_err("two candidates is no answer");

        match err {
            PublishError::RefsUnresolvable { refs, .. } => assert_eq!(refs, vec!["main"]),
            other => panic!("expected RefsUnresolvable, got {other:?}"),
        }
    }

    #[test]
    fn resolve_refs_returns_a_commit_per_name() {
        let repo = make_versioned_fixture_repo();
        let resolved =
            resolve_refs(repo.path(), &["v0.1.0", "v0.2.0", "main"]).expect("all refs resolve");
        assert_eq!(resolved.len(), 3);
        // Each entry is a 40-char hex commit ID and all three are distinct.
        for sha in resolved.values() {
            assert_eq!(sha.len(), 40);
            assert!(sha.chars().all(|c| c.is_ascii_hexdigit()));
        }
        assert!(resolved["v0.1.0"] != resolved["v0.2.0"]);
        assert!(resolved["v0.2.0"] != resolved["main"]);
    }

    #[test]
    fn resolve_refs_combines_multiple_failures_in_one_error() {
        let repo = make_versioned_fixture_repo();
        let err = resolve_refs(repo.path(), &["nope1", "v0.1.0", "nope2"]).expect_err("bad refs");
        match err {
            PublishError::RefsUnresolvable { refs, .. } => {
                // Both bad refs in the error, in input order.
                assert_eq!(refs, vec!["nope1".to_string(), "nope2".to_string()]);
            }
            other => panic!("expected RefsUnresolvable, got {other:?}"),
        }
    }

    #[test]
    fn extract_main_at_ref_returns_per_version_contents() {
        let repo = make_versioned_fixture_repo();
        for (ref_, expected_marker) in [("v0.1.0", "v0.1.0"), ("v0.2.0", "v0.2.0")] {
            let file = extract_main_at_ref(repo.path(), ref_, Path::new("schema.yaml")).unwrap();
            let contents = std::fs::read_to_string(file.path()).unwrap();
            assert_eq!(contents, format!("version: {expected_marker}\n"));
        }
    }

    #[test]
    fn extract_main_at_ref_reads_main_branch_separately_from_tags() {
        // HEAD on `main` carries the v0.3.0-dev marker, distinct from
        // either of the committed tags. The extraction must read each
        // ref's content at that ref's snapshot, not the working tree.
        let repo = make_versioned_fixture_repo();
        let file = extract_main_at_ref(repo.path(), "main", Path::new("schema.yaml")).unwrap();
        let contents = std::fs::read_to_string(file.path()).unwrap();
        assert_eq!(contents, "version: 0.3.0-dev\n");
    }

    #[test]
    fn extract_main_at_ref_errors_for_unknown_ref() {
        let repo = make_versioned_fixture_repo();
        let err = extract_main_at_ref(repo.path(), "v9.9.9", Path::new("schema.yaml"))
            .expect_err("unknown ref");
        match err {
            PublishError::ExtractFailed { ref_, path, .. } => {
                assert_eq!(ref_, "v9.9.9");
                assert_eq!(path, "schema.yaml");
            }
            other => panic!("expected ExtractFailed, got {other:?}"),
        }
    }

    #[test]
    fn extract_main_at_ref_errors_for_unknown_path_at_ref() {
        // The ref exists, but the path doesn't exist at that ref.
        // Common failure mode: the manifest's `files.main` was added
        // *after* the tag we're trying to extract from.
        let repo = make_versioned_fixture_repo();
        let err = extract_main_at_ref(repo.path(), "v0.1.0", Path::new("missing/file.yaml"))
            .expect_err("missing path");
        assert!(matches!(err, PublishError::ExtractFailed { .. }));
    }

    // ----- publish_versioned -----

    /// One version of a fixture: its label, `None` for `main`, and the files
    /// it adds or rewrites.
    pub(crate) type Revision<S> = (Option<&'static str>, Vec<(&'static str, S)>);

    type History = Vec<Revision<String>>;

    pub(crate) fn write_files(dir: &Path, files: &[(&str, impl AsRef<str>)]) {
        for (path, contents) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents.as_ref()).unwrap();
        }
    }

    /// `history` as a repo: a commit on `main` for each entry, tagged when
    /// it has a label. One `git fast-import` writes them all, because
    /// starting git is what a fixture spends its time on, above all on
    /// Windows.
    pub(crate) fn repo_of<S: AsRef<str>>(history: &[Revision<S>]) -> tempfile::TempDir {
        let mut stream = String::new();
        for (tag, files) in history {
            stream.push_str(
                "commit refs/heads/main\n\
                 committer Test <test@example.com> 1700000000 +0000\n\
                 data 7\nrelease\n",
            );
            for (path, contents) in files {
                let contents = contents.as_ref();
                stream.push_str(&format!(
                    "M 100644 inline {path}\ndata {}\n{contents}\n",
                    contents.len()
                ));
            }
            if let Some(tag) = tag {
                stream.push_str(&format!("reset refs/tags/{tag}\nfrom refs/heads/main\n"));
            }
        }

        let tmp = init_repo();
        let path = tmp.path();
        let mut import = git_in(path)
            .args(["fast-import", "--quiet"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("git available on PATH");
        import
            .stdin
            .take()
            .unwrap()
            .write_all(stream.as_bytes())
            .unwrap();
        assert!(import.wait().unwrap().success(), "git fast-import failed");
        // Written here, not checked out: git on Windows may turn a
        // checked-out file's line endings into CRLF.
        for (_, files) in history {
            write_files(path, files);
        }
        run(path, &["reset", "--quiet"]);
        tmp
    }

    /// `history` as plain folders: `main` at the root, and each released
    /// version in its own [`version_folder`].
    fn folders_of(history: &History) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (i, (label, files)) in history.iter().enumerate() {
            write_files(tmp.path(), files);
            if let Some(label) = label {
                for (_, files) in &history[..=i] {
                    write_files(&version_folder(tmp.path(), label), files);
                }
            }
        }
        tmp
    }

    fn version_folder(root: &Path, label: &str) -> PathBuf {
        root.join(".versions").join(label)
    }

    /// [`publish_versioned`] with the folders of [`folders_of`] standing in
    /// for the refs, so a rule about the pages needs no repository.
    fn publish_folders(
        root: &Path,
        cfg: &PublishConfig,
        output_dir: &Path,
    ) -> Result<usize, PublishError> {
        let publishing = cfg.publishing.as_ref().unwrap();
        let editions = edition_layout(root, cfg, publishing, output_dir)?;
        let folders: std::collections::BTreeMap<&str, PathBuf> = build_order(publishing)?
            .into_iter()
            .map(|label| {
                let folder = if publishing.edge.as_deref() == Some(label) {
                    root.to_path_buf()
                } else {
                    version_folder(root, label)
                };
                (label, folder)
            })
            .collect();
        build_pages(
            root,
            cfg,
            publishing,
            output_dir,
            editions.as_ref(),
            |label| BuildSource::WorkingTree(&folders[label]),
        )
    }

    /// A `schema.yaml` that is a real (minimal) LinkML schema at each tag —
    /// enough that the HTML writer can run end-to-end against it — with
    /// `main` beyond `v0.2.0` so the edge build differs.
    fn linkml_history() -> History {
        let release = |tag: &str, version: &str| {
            let schema = format!(
                "id: https://example.org/{tag}\n\
                 name: fixture_{version}\n\
                 version: {version}\n\
                 prefixes:\n  schema: https://example.org/\n\
                 default_prefix: schema\n\
                 classes:\n  Thing:\n    description: a thing\n"
            );
            vec![("schema.yaml", schema)]
        };
        let edge = "id: https://example.org/main\n\
             name: fixture_edge\n\
             version: 0.3.0-dev\n\
             prefixes:\n  schema: https://example.org/\n\
             default_prefix: schema\n\
             classes:\n  Thing:\n    description: a thing\n  EdgeOnly:\n    description: only on edge\n";
        vec![
            (Some("v0.1.0"), release("v0.1.0", "0.1.0")),
            (Some("v0.2.0"), release("v0.2.0", "0.2.0")),
            (None, vec![("schema.yaml", edge.to_string())]),
        ]
    }

    fn make_versioned_linkml_repo() -> tempfile::TempDir {
        repo_of(&linkml_history())
    }

    fn make_publish_cfg_with_versions(
        versions: Vec<&str>,
        edge: Option<&str>,
        current: &str,
    ) -> PublishConfig {
        PublishConfig {
            instances: Vec::new(),
            editions: None,
            schema: SchemaInfo {
                name: "fixture".into(),
                version: "0.2.0".into(),
                linkml: "1.7.0".into(),
            },
            files: FileMapping {
                main: PathBuf::from("schema.yaml"),
            },
            publishing: Some(PublishingConfig {
                versions: Some(versions.into_iter().map(String::from).collect()),
                edge: edge.map(String::from),
                current: Some(current.into()),
                url_pattern: default_url_pattern(),
                site_root_url: default_site_root_url(),
                site_title: None,
                output_dir: PathBuf::from("site/schema"),
                format: default_format(),
                layout: crate::html_writer::PageLayout::default(),
                schema_sections: default_schema_sections(),
                pages: std::collections::BTreeMap::new(),
            }),
            label_sources: std::collections::BTreeMap::new(),
            book_link: None,
        }
    }

    /// `v0.1.0` shares an `identifier` slot and narrows one class to a `key`
    /// through `slot_usage`, the form a load now refuses, and `main` holds
    /// `main_schema`.
    fn released_before_the_identifier_key_refusal(main_schema: &str) -> History {
        vec![
            (
                Some("v0.1.0"),
                vec![("schema.yaml", OLD_FORM_SCHEMA.to_string())],
            ),
            (None, vec![("schema.yaml", main_schema.to_string())]),
        ]
    }

    const OLD_FORM_SCHEMA: &str = "id: https://example.org/s\nname: s\ndefault_range: string\n\
         slots:\n  id:\n    identifier: true\n\
         classes:\n  Shared:\n    slots: [id]\n  \
         Scoped:\n    slots: [id]\n    slot_usage:\n      id:\n        key: true\n";

    #[test]
    fn a_released_version_the_identifier_key_refusal_rejects_still_publishes() {
        let settled = "id: https://example.org/s\nname: s\ndefault_range: string\n\
             slots:\n  id:\n    required: true\n\
             classes:\n  Shared:\n    slots: [id]\n    slot_usage:\n      id:\n        identifier: true\n  \
             Scoped:\n    slots: [id]\n    slot_usage:\n      id:\n        key: true\n";
        let folder = folders_of(&released_before_the_identifier_key_refusal(settled));
        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0"], Some("main"), "v0.1.0");
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path())
            .expect("a released version renders under the rule it was released with");
        assert!(out.path().join("v0.1.0/index.html").exists());
        assert!(out.path().join("main/index.html").exists());
    }

    #[test]
    fn an_edge_build_the_identifier_key_refusal_rejects_fails_the_publish() {
        let folder = folders_of(&released_before_the_identifier_key_refusal(OLD_FORM_SCHEMA));
        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0"], Some("main"), "v0.1.0");
        let out = tempfile::tempdir().unwrap();
        let err = publish_folders(folder.path(), &cfg, out.path())
            .expect_err("the edge is held to the current rule");
        let msg = err.to_string();
        assert!(
            msg.contains("`main`") && msg.contains("cannot be both"),
            "the error names the edge build and the rule; got: {msg}"
        );
    }

    #[test]
    fn user_supplied_url_pattern_survives_to_rendered_html() {
        // Back-compat: when the manifest sets `url_pattern` explicitly,
        // the rendered HTML must use that exact pattern (substituted),
        // not silently fall back to the new parent-relative default.
        // Consumers with non-standard hosting may need an absolute
        // pattern; this test pins that escape hatch.
        let folder = folders_of(&linkml_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.2.0");
        cfg.publishing.as_mut().unwrap().url_pattern = "/custom/path/{version}/".into();
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");

        let stale = std::fs::read_to_string(out.path().join("v0.1.0/index.html")).unwrap();
        assert!(
            stale.contains("/custom/path/v0.2.0/"),
            "stale banner must use the user-supplied url_pattern verbatim"
        );
        // The new parent-relative default must NOT leak through when
        // the user overrides — otherwise we've broken back-compat.
        assert!(
            !stale.contains("../v0.2.0/"),
            "default parent-relative pattern must not leak when user supplies url_pattern"
        );
    }

    #[test]
    fn publish_versioned_errors_when_publishing_section_absent() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = PublishConfig {
            instances: Vec::new(),
            editions: None,
            schema: SchemaInfo {
                name: "x".into(),
                version: "0.1.0".into(),
                linkml: "1.7.0".into(),
            },
            files: FileMapping {
                main: PathBuf::from("schema.yaml"),
            },
            publishing: None,
            label_sources: std::collections::BTreeMap::new(),
            book_link: None,
        };
        let out = tempfile::tempdir().unwrap();
        let err =
            publish_versioned(dir.path(), &cfg, out.path(), false).expect_err("no publishing");
        assert!(matches!(err, PublishError::MissingPublishingSection));
    }

    #[test]
    fn parses_instances_entries() {
        let toml = r#"
[schema]
name = "fixture"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[[instances]]
name = "catalog"
data = "data/instances.yaml"
default = true

[[instances]]
name = "extra"
data = "data/extra.yaml"
"#;
        let cfg: PublishConfig = toml.parse().expect("parses");
        assert_eq!(cfg.instances.len(), 2);
        assert!(cfg.instances[0].default);
        assert_eq!(cfg.instances[0].name, "catalog");
        assert_eq!(cfg.instances[1].data, PathBuf::from("data/extra.yaml"));
        assert!(!cfg.instances[1].default);
    }

    /// The retired `exemplar` is the unknown key a stale manifest carries;
    /// the error names it and lists the accepted keys, `default` among
    /// them, which is the hint a producer migrates by.
    #[test]
    fn rejects_an_unknown_instances_key_naming_it_and_the_accepted_keys() {
        let toml = r#"
[schema]
name = "fixture"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[[instances]]
name = "a"
data = "a.yaml"
exemplar = true
"#;
        let err = toml.parse::<PublishConfig>().unwrap_err().to_string();
        assert!(
            err.contains("`exemplar`") && err.contains("`default`"),
            "the unknown key is refused by name and the accepted keys are listed; got: {err}"
        );
    }

    #[test]
    fn rejects_two_default_instances() {
        let toml = r#"
[schema]
name = "fixture"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[[instances]]
name = "a"
data = "a.yaml"
default = true

[[instances]]
name = "b"
data = "b.yaml"
default = true
"#;
        let err = toml.parse::<PublishConfig>().unwrap_err();
        assert!(
            err.to_string().contains("default"),
            "two defaults must fail naming the conflict; got: {err}"
        );
    }

    /// A schema with a `tree_root` container: v0.1.0 predates the data
    /// file, v0.2.0 (and `main`) carry it.
    fn instance_history() -> History {
        let schema = concat!(
            "id: https://example.org/wine\n",
            "name: fixture_wine\n",
            "version: 0.1.0\n",
            "prefixes:\n",
            "  wine: https://example.org/wine/\n",
            "default_prefix: wine\n",
            "default_range: string\n",
            "classes:\n",
            "  Catalog:\n",
            "    tree_root: true\n",
            "    attributes:\n",
            "      wines:\n",
            "        range: Wine\n",
            "        multivalued: true\n",
            "  Wine:\n",
            "    attributes:\n",
            "      id:\n",
            "        identifier: true\n",
            "      name:\n",
            "        range: string\n",
        );
        vec![
            (Some("v0.1.0"), vec![("schema.yaml", schema.to_string())]),
            (
                Some("v0.2.0"),
                vec![
                    (
                        "data/instances.yaml",
                        "wines:\n  - id: morgon\n    name: Morgon\n".to_string(),
                    ),
                    (
                        "data/preview.yaml",
                        "wines:\n  - id: previewWine\n    name: Preview Pinot\n".to_string(),
                    ),
                ],
            ),
        ]
    }

    fn make_repo_with_instance_data() -> tempfile::TempDir {
        repo_of(&instance_history())
    }

    /// A project that consumes a dependency schema (`path:` package in-tree)
    /// and curates instance data for it: v0.1.0 predates the dependency,
    /// the manifest, and the data; v0.2.0 (and `main`) carry all
    /// three. The dep data's `related` reference points outside the
    /// dataset, so the page draws it as an external node.
    fn dependency_history() -> History {
        let mut history = instance_history();
        let (_, v0_2_0) = history.last_mut().unwrap();
        v0_2_0.extend([
            (
                "dep-pkg/panschema-publish.toml",
                concat!(
                    "[schema]\n",
                    "name = \"cqa\"\n",
                    "version = \"0.1.0\"\n",
                    "linkml = \"1.7.0\"\n",
                    "\n",
                    "[files]\n",
                    "main = \"cqa.yaml\"\n",
                )
                .to_string(),
            ),
            (
                "dep-pkg/cqa.yaml",
                concat!(
                    "id: https://example.org/cqa\n",
                    "name: fixture_cqa\n",
                    "version: 0.1.0\n",
                    "prefixes:\n",
                    "  cqa: https://example.org/cqa/\n",
                    "default_prefix: cqa\n",
                    "default_range: string\n",
                    "classes:\n",
                    "  Ledger:\n",
                    "    tree_root: true\n",
                    "    attributes:\n",
                    "      assessments:\n",
                    "        range: Assessment\n",
                    "        multivalued: true\n",
                    "  Assessment:\n",
                    "    attributes:\n",
                    "      id:\n",
                    "        identifier: true\n",
                    "      verdict:\n",
                    "        range: string\n",
                    "      related:\n",
                    "        range: Assessment\n",
                )
                .to_string(),
            ),
            (
                "panschema.toml",
                "[schemas.cqa]\npath = \"./dep-pkg\"\n".to_string(),
            ),
            (
                "data/assessments.yaml",
                concat!(
                    "assessments:\n",
                    "  - id: a1\n",
                    "    verdict: pass\n",
                    "    related: https://example.org/wine/offsite\n",
                )
                .to_string(),
            ),
            (
                "data/extra-assessments.yaml",
                "assessments:\n  - id: x1\n    verdict: fail\n".to_string(),
            ),
        ]);
        history
    }

    fn make_repo_with_dependency_data() -> tempfile::TempDir {
        repo_of(&dependency_history())
    }

    fn dep_entry() -> InstanceEntry {
        InstanceEntry {
            name: "assessments".into(),
            data: PathBuf::from("data/assessments.yaml"),
            default: false,
            schema: Some("cqa".into()),
        }
    }

    fn own_entry(name: &str, data: &str) -> InstanceEntry {
        InstanceEntry {
            name: name.into(),
            data: PathBuf::from(data),
            default: false,
            schema: None,
        }
    }

    /// A consumer refuses to name a dataset that leads out of its package,
    /// so the producer is refused first.
    #[test]
    fn check_dataset_paths_refuses_an_entry_that_leads_out_of_the_package() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("pkg");
        std::fs::create_dir_all(pkg.join("data")).unwrap();
        std::fs::write(pkg.join("data/in.yaml"), "x: 1\n").unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.instances.push(own_entry("inside", "data/in.yaml"));
        check_dataset_paths(&pkg, &cfg).expect("an entry inside the package passes");

        cfg.instances.push(own_entry("leak", "../outside.yaml"));
        match check_dataset_paths(&pkg, &cfg) {
            Err(PublishError::DatasetOutsidePackage { name, data }) => {
                assert_eq!(
                    (name.as_str(), data.as_path()),
                    ("leak", Path::new("../outside.yaml"))
                );
            }
            other => panic!("expected DatasetOutsidePackage, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn check_dataset_paths_refuses_an_entry_that_links_out_of_the_package() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("pkg");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(tmp.path().join("outside.yaml"), "x: 1\n").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("outside.yaml"), pkg.join("data.yaml")).unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.instances.push(own_entry("linked", "data.yaml"));
        assert!(
            matches!(
                check_dataset_paths(&pkg, &cfg),
                Err(PublishError::DatasetOutsidePackage { ref name, .. }) if name == "linked"
            ),
            "a symlink out of the package is refused like `../`"
        );
    }

    #[cfg(unix)]
    #[test]
    fn check_dataset_paths_names_an_entry_whose_path_cannot_be_resolved() {
        let tmp = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("loop.yaml", tmp.path().join("loop.yaml")).unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.instances.push(own_entry("looped", "loop.yaml"));
        match check_dataset_paths(tmp.path(), &cfg) {
            Err(PublishError::DatasetUnreadable { name, data, .. }) => {
                assert_eq!(
                    (name.as_str(), data.as_path()),
                    ("looped", Path::new("loop.yaml"))
                );
            }
            other => panic!("expected DatasetUnreadable, got {other:?}"),
        }
    }

    #[test]
    fn publishing_the_working_tree_without_an_edge_builds_nothing_from_it_to_check() {
        let repo = make_versioned_linkml_repo();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.instances.push(own_entry("leak", "../outside.yaml"));
        let out = tempfile::tempdir().unwrap();
        publish_versioned(repo.path(), &cfg, out.path(), true)
            .expect("with no edge the working tree is not built, so nothing is refused");
    }

    #[test]
    fn an_edge_built_from_a_ref_refuses_a_dataset_path_that_climbs_out() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], Some("main"), "v0.2.0");
        cfg.instances.push(own_entry("leak", "../outside.yaml"));
        let out = tempfile::tempdir().unwrap();
        let result = publish_versioned(dir.path(), &cfg, out.path(), false);
        assert!(
            matches!(result, Err(PublishError::DatasetOutsidePackage { .. })),
            "got: {result:?}"
        );
    }

    #[test]
    fn climbs_out_reads_a_path_as_written() {
        for (path, climbs) in [
            ("data/x.yaml", false),
            ("./data/../x.yaml", false),
            ("..", true),
            ("../x.yaml", true),
            ("data/../../x.yaml", true),
        ] {
            assert_eq!(climbs_out(Path::new(path)), climbs, "`{path}`");
        }
        let absolute = std::env::temp_dir().join("x.yaml");
        assert!(climbs_out(&absolute), "an absolute path leaves the package");
    }

    #[test]
    fn publishing_the_working_tree_refuses_a_dataset_outside_the_package_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], Some("main"), "v0.2.0");
        cfg.instances.push(own_entry("leak", "../outside.yaml"));
        let out = tempfile::tempdir().unwrap();
        let result = publish_versioned(dir.path(), &cfg, out.path(), true);
        assert!(
            matches!(result, Err(PublishError::DatasetOutsidePackage { .. })),
            "got: {result:?}"
        );
        assert_eq!(
            std::fs::read_dir(out.path()).unwrap().count(),
            0,
            "nothing is written before the refusal"
        );
    }

    #[test]
    fn dependency_entries_publish_on_the_dependencys_page() {
        let repo = make_repo_with_dependency_data();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.2.0");
        cfg.instances.push(InstanceEntry {
            name: "catalog".into(),
            data: PathBuf::from("data/instances.yaml"),
            default: true,
            schema: None,
        });
        cfg.instances.push(dep_entry());
        cfg.instances.push(InstanceEntry {
            name: "extra-assessments".into(),
            data: PathBuf::from("data/extra-assessments.yaml"),
            default: false,
            schema: Some("cqa".into()),
        });
        let out = tempfile::tempdir().unwrap();
        publish_versioned(repo.path(), &cfg, out.path(), false).expect("publish succeeds");

        let dep_page = std::fs::read_to_string(out.path().join("cqa/v0.2.0/index.html"))
            .expect("the dependency page publishes under its own directory");
        assert!(
            dep_page.contains("ind-x1"),
            "every entry naming the dependency shares its one page"
        );
        assert!(
            dep_page.contains("Assessment"),
            "the dependency page renders the dependency's schema"
        );
        assert!(
            dep_page.contains("ind-a1"),
            "the dependency page embeds the entry's dataset"
        );
        assert!(
            dep_page.contains("external:"),
            "a reference leaving the dataset draws as an external node"
        );
        assert!(
            !dep_page.contains("v0.1.0"),
            "the dependency page's version dropdown offers only refs where the page exists"
        );

        assert!(
            !out.path().join("cqa/v0.1.0").exists(),
            "no dependency page is built for a ref that predates its data"
        );
        let dep_current = std::fs::read_to_string(out.path().join("cqa/current/index.html"))
            .expect("the dependency page gets a current/ alias when current is present there");
        assert!(dep_current.contains("ind-a1"));

        let own = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();
        assert!(
            own.contains("ind-morgon"),
            "the own page keeps its own datasets"
        );
        assert!(
            own.contains("instances.yaml"),
            "provenance names the declared file, not the one it was extracted to"
        );
        assert!(
            !own.contains("ind-a1"),
            "a dataset published to a dependency page leaves the own page"
        );
        assert!(
            out.path().join("v0.1.0/index.html").exists(),
            "the own page still builds at every ref"
        );
    }

    #[test]
    fn dependency_page_composes_independently_of_the_own_page() {
        let folder = folders_of(&dependency_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.instances.push(dep_entry());
        cfg.publishing.as_mut().unwrap().pages.insert(
            "cqa".into(),
            PageConfig {
                dir: None,
                layout: None,
                schema_sections: Some(false),
            },
        );
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");

        let own = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();
        assert!(
            own.contains(r#"<section id="classes">"#),
            "the own page keeps its schema sections"
        );
        let dep_page = std::fs::read_to_string(out.path().join("cqa/v0.2.0/index.html")).unwrap();
        assert!(
            !dep_page.contains(r#"<section id="classes">"#),
            "pages.cqa.schema_sections = false strips the dependency page's schema reference"
        );
        assert!(dep_page.contains("ind-a1"));

        // A configured `dir` moves the page inside the output tree, and a
        // per-page layout leads with the instance graph.
        cfg.publishing.as_mut().unwrap().pages.insert(
            "cqa".into(),
            PageConfig {
                dir: Some("contracts".into()),
                layout: Some(crate::html_writer::PageLayout::InstancesFirst),
                schema_sections: None,
            },
        );
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");
        assert!(
            !out.path().join("cqa").exists(),
            "a configured dir replaces the dependency-name default"
        );
        let dep_page =
            std::fs::read_to_string(out.path().join("contracts/v0.2.0/index.html")).unwrap();
        let instances_at = dep_page
            .find(r#"<section id="individuals""#)
            .expect("instance section renders");
        let classes_at = dep_page
            .find(r#"<section id="classes">"#)
            .expect("schema sections render by default");
        assert!(
            instances_at < classes_at,
            "pages.cqa.layout = instances-first leads with the instance graph"
        );
    }

    #[test]
    fn a_dependency_page_absent_at_current_skips_its_alias() {
        let folder = folders_of(&dependency_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.1.0");
        cfg.instances.push(dep_entry());
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");

        assert!(
            out.path().join("current/index.html").exists(),
            "the own page's alias still points at the configured current"
        );
        assert!(
            !out.path().join("cqa/current").exists(),
            "a page absent at the configured current publishes without an alias"
        );
        assert!(out.path().join("cqa/v0.2.0/index.html").exists());
    }

    #[test]
    fn publishing_to_an_undeclared_dependency_is_a_config_error() {
        let folder = folders_of(&dependency_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        let mut entry = dep_entry();
        entry.schema = Some("nimbly".into());
        cfg.instances.push(entry);
        let out = tempfile::tempdir().unwrap();
        let err = publish_folders(folder.path(), &cfg, out.path())
            .expect_err("an undeclared dependency must fail the publish");
        let msg = err.to_string();
        assert!(
            msg.contains("nimbly") && msg.contains("assessments"),
            "the error names the entry and the missing dependency; got: {msg}"
        );
    }

    #[test]
    fn edge_worktree_build_renders_the_working_tree_data() {
        let repo = make_repo_with_instance_data();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], Some("main"), "v0.2.0");
        cfg.instances.push(InstanceEntry {
            name: "catalog".into(),
            data: PathBuf::from("data/instances.yaml"),
            default: true,
            schema: None,
        });
        let out = tempfile::tempdir().unwrap();
        publish_versioned(repo.path(), &cfg, out.path(), true).expect("publish succeeds");
        let edge = std::fs::read_to_string(out.path().join("main/index.html")).unwrap();
        assert!(
            edge.contains("ind-morgon"),
            "the edge build must render the working tree's data file"
        );
    }

    #[test]
    fn a_non_conforming_a_box_is_reported_but_still_publishes() {
        // Conformance violations are a note, not an abort: aborting would make
        // an already-tagged version unpublishable because of data committed at
        // that ref. The page still builds, carrying the data as authored.
        let folder = folders_of(&instance_history());
        std::fs::write(
            folder.path().join("data/instances.yaml"),
            "wines:\n  - id: morgon\n    name: Morgon\n  - id: morgon\n    name: Morgon Again\n",
        )
        .unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], Some("main"), "v0.2.0");
        cfg.instances.push(InstanceEntry {
            name: "catalog".into(),
            data: PathBuf::from("data/instances.yaml"),
            default: true,
            schema: None,
        });
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path())
            .expect("a violation must not fail the publish");
        let edge = std::fs::read_to_string(out.path().join("main/index.html")).unwrap();
        assert!(
            edge.contains("ind-morgon"),
            "the page still renders the A-box it was given"
        );
    }

    #[test]
    fn publish_embeds_every_declared_instance_graph_with_the_default_open() {
        // Two curated datasets declared, the second marked default: both
        // must reach the published page, with the default the one that opens.
        let folder = folders_of(&instance_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.instances.push(InstanceEntry {
            name: "preview".into(),
            data: PathBuf::from("data/preview.yaml"),
            default: false,
            schema: None,
        });
        cfg.instances.push(InstanceEntry {
            name: "catalog".into(),
            data: PathBuf::from("data/instances.yaml"),
            default: true,
            schema: None,
        });
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");
        let html = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();

        assert!(
            html.contains(">preview") && html.contains(">catalog"),
            "both declared datasets must be offered by name"
        );
        assert!(
            html.contains("ind-previewWine") && html.contains("ind-morgon"),
            "both datasets' individuals must render"
        );
        assert!(
            html.contains(r#"data-instance-dataset="0" hidden>"#),
            "the non-default dataset's panel starts hidden"
        );
        assert!(
            html.contains(r#"data-instance-dataset="1">"#),
            "the default is the dataset that opens"
        );
        assert!(
            !html.contains("declared but not published"),
            "nothing is left unpublished, so nothing should say so"
        );
    }

    #[test]
    fn publish_skips_a_dataset_absent_at_a_ref_and_keeps_the_rest() {
        // `data/preview.yaml` lands only in v0.2.0, so publishing v0.1.0 has
        // to skip it rather than fail — and still carry what does exist.
        let repo = make_repo_with_instance_data();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.2.0");
        cfg.instances.push(InstanceEntry {
            name: "preview".into(),
            data: PathBuf::from("data/preview.yaml"),
            default: false,
            schema: None,
        });
        let out = tempfile::tempdir().unwrap();
        publish_versioned(repo.path(), &cfg, out.path(), false).expect("publish succeeds");

        let old_version = std::fs::read_to_string(out.path().join("v0.1.0/index.html")).unwrap();
        assert!(
            old_version.contains("No instances defined in this schema."),
            "a ref predating the data file publishes without that instance graph"
        );
        let new_version = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();
        assert!(
            new_version.contains("ind-previewWine"),
            "the ref that has the file still renders it"
        );
    }

    #[test]
    fn worktree_build_without_the_data_file_publishes_without_that_dataset() {
        // The release has the data file and the working tree does not: the
        // edge/worktree build must note-and-skip, not fail trying to read a
        // missing file.
        let folder = folders_of(&instance_history());
        std::fs::remove_file(folder.path().join("data/instances.yaml")).unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], Some("main"), "v0.2.0");
        cfg.instances.push(InstanceEntry {
            name: "catalog".into(),
            data: PathBuf::from("data/instances.yaml"),
            default: true,
            schema: None,
        });
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");
        let edge = std::fs::read_to_string(out.path().join("main/index.html")).unwrap();
        assert!(
            !edge.contains("ind-morgon"),
            "a missing working-tree data file publishes without that dataset"
        );
    }

    #[test]
    fn publish_carries_the_default_dataset_per_version() {
        let folder = folders_of(&instance_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.2.0");
        cfg.instances.push(InstanceEntry {
            name: "catalog".into(),
            data: PathBuf::from("data/instances.yaml"),
            default: true,
            schema: None,
        });
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");

        // v0.2.0's ref carries the data file → the page embeds the dataset
        // (sidebar entry + individual card).
        let v02 = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();
        assert!(
            v02.contains(r##"href="#instance-graph""##),
            "the sidebar's Instances group is present"
        );
        assert!(v02.contains("ind-morgon"), "individual card present");

        // v0.1.0 predates the data file → published without an instance
        // graph, not failed.
        let v01 = std::fs::read_to_string(out.path().join("v0.1.0/index.html")).unwrap();
        assert!(
            !v01.contains("ind-morgon"),
            "a ref without the data file publishes without that dataset"
        );
    }

    /// A publish config whose release list is left to the tags.
    fn make_publish_cfg_from_tags(edge: Option<&str>) -> PublishConfig {
        let mut cfg = make_publish_cfg_with_versions(vec![], edge, "");
        let publishing = cfg.publishing.as_mut().unwrap();
        publishing.versions = None;
        publishing.current = None;
        cfg
    }

    #[test]
    fn a_derived_tag_without_the_schema_names_itself_and_the_way_out() {
        let repo = repo_of(&[
            (Some("v0.0.1"), vec![("README.md", "before the schema\n")]),
            (
                Some("v0.1.0"),
                vec![(
                    "schema.yaml",
                    "id: https://example.org/v0.1.0\nname: fixture\nversion: 0.1.0\n\
                     prefixes:\n  schema: https://example.org/\ndefault_prefix: schema\n\
                     classes:\n  Thing:\n    description: a thing\n",
                )],
            ),
        ]);
        let path = repo.path();
        let out = tempfile::tempdir().unwrap();

        let err = publish_versioned(path, &make_publish_cfg_from_tags(None), out.path(), false)
            .unwrap_err();

        assert!(
            matches!(&err, PublishError::DerivedTag { tag, source }
                if tag == "v0.0.1" && matches!(**source, PublishError::ExtractFailed { .. })),
            "expected DerivedTag over ExtractFailed, got {err:?}"
        );
        assert!(
            err.to_string().contains("list [publishing].versions"),
            "{err}"
        );

        // The same tag listed by hand is reported as itself.
        let listed = make_publish_cfg_with_versions(vec!["v0.0.1", "v0.1.0"], None, "v0.1.0");
        let err = publish_versioned(path, &listed, out.path(), false).unwrap_err();
        assert!(
            matches!(err, PublishError::ExtractFailed { ref ref_, .. } if ref_ == "v0.0.1"),
            "expected ExtractFailed, got {err:?}"
        );
    }

    /// A tag listed by hand is reported as itself, and so is a ref the
    /// release list does not hold.
    #[test]
    fn a_release_older_than_every_edition_is_hinted_only_when_its_tag_was_derived() {
        let older = |version: &str| PublishError::ReleaseBeforeFirstEdition {
            version: version.to_string(),
            edition: "1".to_string(),
            from: "v0.2.0".to_string(),
        };
        let from_tags: PublishingConfig = toml::from_str("edge = \"main\"").unwrap();
        let resolved = PublishingConfig {
            versions: Some(vec!["v0.1.0".to_string()]),
            current: Some("v0.1.0".to_string()),
            ..from_tags.clone()
        };

        let hinted = hint_if_derived(older("v0.1.0"), &from_tags, &resolved);
        assert!(
            matches!(&hinted, PublishError::DerivedTag { tag, source }
                if tag == "v0.1.0"
                    && matches!(**source, PublishError::ReleaseBeforeFirstEdition { .. })),
            "expected DerivedTag over ReleaseBeforeFirstEdition, got {hinted:?}"
        );
        for (version, listed) in [("v0.1.0", &resolved), ("v0.0.9", &from_tags)] {
            let plain = hint_if_derived(older(version), listed, &resolved);
            assert!(
                matches!(plain, PublishError::ReleaseBeforeFirstEdition { .. }),
                "`{version}`: expected the error as it came, got {plain:?}"
            );
        }
    }

    #[test]
    fn a_derived_tag_whose_schema_does_not_load_names_itself_too() {
        let repo = make_versioned_linkml_repo();
        let path = repo.path();
        std::fs::write(path.join("schema.yaml"), "classes: [not a schema\n").unwrap();
        run(path, &["add", "schema.yaml"]);
        run(path, &["commit", "-m", "a broken schema", "--quiet"]);
        run(path, &["tag", "v0.3.0"]);
        let out = tempfile::tempdir().unwrap();

        let err = publish_versioned(path, &make_publish_cfg_from_tags(None), out.path(), false)
            .unwrap_err();

        assert!(
            matches!(&err, PublishError::DerivedTag { tag, source }
                if tag == "v0.3.0" && matches!(**source, PublishError::GenerateFailed { .. })),
            "expected DerivedTag over GenerateFailed, got {err:?}"
        );
    }

    #[test]
    fn a_dependency_page_directory_equal_to_a_derived_tag_is_refused() {
        let repo = make_versioned_linkml_repo();
        let mut cfg = make_publish_cfg_from_tags(None);
        cfg.instances.push(InstanceEntry {
            name: "records".into(),
            data: PathBuf::from("data/records.yaml"),
            default: false,
            schema: Some("v0.1.0".into()),
        });
        let out = tempfile::tempdir().unwrap();

        let err = publish_versioned(repo.path(), &cfg, out.path(), false).unwrap_err();

        assert!(
            matches!(err, PublishError::InvalidSegment { ref value, .. } if value == "v0.1.0"),
            "expected InvalidSegment, got {err:?}"
        );
    }

    #[test]
    fn publish_versioned_builds_every_tag_when_the_release_list_is_omitted() {
        let repo = make_versioned_linkml_repo();
        let mut cfg = make_publish_cfg_with_versions(vec![], Some("main"), "main");
        let publishing = cfg.publishing.as_mut().unwrap();
        publishing.versions = None;
        publishing.current = None;
        let out = tempfile::tempdir().unwrap();

        let built =
            publish_versioned(repo.path(), &cfg, out.path(), false).expect("publish succeeds");

        assert_eq!(built, 3, "v0.1.0, v0.2.0 and the edge");
        assert!(out.path().join("v0.1.0/index.html").is_file());
        assert!(out.path().join("v0.2.0/index.html").is_file());
        assert!(out.path().join("main/index.html").is_file());
        let current = std::fs::read(out.path().join("current/index.html")).unwrap();
        let v02 = std::fs::read(out.path().join("v0.2.0/index.html")).unwrap();
        assert_eq!(current, v02, "the newest release is current, not the edge");
    }

    #[test]
    fn publish_versioned_builds_edge_when_configured() {
        let repo = make_versioned_linkml_repo();
        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0"], Some("main"), "v0.1.0");
        let out = tempfile::tempdir().unwrap();
        publish_versioned(repo.path(), &cfg, out.path(), false).expect("publish succeeds");
        assert!(out.path().join("v0.1.0/index.html").is_file());
        assert!(out.path().join("main/index.html").is_file());
        // The edge schema declares an EdgeOnly class that v0.1.0 doesn't —
        // proves the HTML for `main` came from a different schema than v0.1.0.
        let edge_html = std::fs::read_to_string(out.path().join("main/index.html")).unwrap();
        assert!(edge_html.contains("EdgeOnly"));
        let v01_html = std::fs::read_to_string(out.path().join("v0.1.0/index.html")).unwrap();
        assert!(!v01_html.contains("EdgeOnly"));
    }

    #[test]
    fn current_is_byte_copy_of_configured_version() {
        let folder = folders_of(&linkml_history());
        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.2.0");
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");
        // current/ exists, contains an index.html byte-equal to v0.2.0's.
        let current_html = std::fs::read(out.path().join("current/index.html")).unwrap();
        let v02_html = std::fs::read(out.path().join("v0.2.0/index.html")).unwrap();
        assert_eq!(current_html, v02_html);
    }

    #[test]
    fn current_can_alias_edge() {
        // Edge case: `current` points at `edge` instead of a released
        // version. Validated at parse time; orchestration must build
        // edge's output and copy it into current/.
        let folder = folders_of(&linkml_history());
        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0"], Some("main"), "main");
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");
        let current = std::fs::read(out.path().join("current/index.html")).unwrap();
        let edge = std::fs::read(out.path().join("main/index.html")).unwrap();
        assert_eq!(current, edge);
    }

    /// A CI build of a tag checks the tag out detached, with the edge
    /// branch present only as `origin/<edge>`; the edge page still
    /// builds, from that branch's content.
    #[test]
    fn publish_versioned_builds_the_edge_from_a_remote_tracking_branch() {
        let repo = make_versioned_linkml_repo();
        detach_at_tag_keeping_main_remote_only(repo.path());
        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], Some("main"), "v0.2.0");
        let out = tempfile::tempdir().unwrap();

        publish_versioned(repo.path(), &cfg, out.path(), false)
            .expect("the edge resolves through its remote-tracking ref");

        let edge = std::fs::read_to_string(out.path().join("main/index.html")).unwrap();
        assert!(
            edge.contains("EdgeOnly"),
            "the edge page is built from origin/main's schema, not a tag's"
        );
    }

    /// A schema file missing at a version is reported against the
    /// manifest's name for that version, not the commit it resolved to.
    #[test]
    fn publish_versioned_names_the_version_whose_schema_file_is_missing() {
        let repo = make_versioned_linkml_repo();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.1.0"], None, "v0.1.0");
        cfg.files.main = PathBuf::from("renamed.yaml");
        let out = tempfile::tempdir().unwrap();

        let err = publish_versioned(repo.path(), &cfg, out.path(), false)
            .expect_err("no version carries renamed.yaml");

        match err {
            PublishError::ExtractFailed { ref_, path, .. } => {
                assert_eq!(ref_, "v0.1.0");
                assert_eq!(path, "renamed.yaml");
            }
            other => panic!("expected ExtractFailed, got {other:?}"),
        }
    }

    #[test]
    fn publish_versioned_combines_unresolved_refs_into_one_error() {
        let repo = make_versioned_linkml_repo();
        let cfg = make_publish_cfg_with_versions(
            vec!["v0.1.0", "v9.9.9"],
            Some("not-a-real-branch"),
            "v0.1.0",
        );
        let out = tempfile::tempdir().unwrap();
        let err = publish_versioned(repo.path(), &cfg, out.path(), false).expect_err("bad refs");
        match err {
            PublishError::RefsUnresolvable { refs, .. } => {
                assert!(refs.contains(&"v9.9.9".to_string()));
                assert!(refs.contains(&"not-a-real-branch".to_string()));
            }
            other => panic!("expected RefsUnresolvable, got {other:?}"),
        }
        // No partial state: outputs for any version must not exist.
        assert!(!out.path().join("v0.1.0").exists());
    }

    #[test]
    fn injects_version_dropdown_into_each_page() {
        // Every per-version page must carry the dropdown listing all
        // versions in the cohort (edge first, then released versions
        // in manifest order). The dropdown's selected option matches
        // the page's own version.
        let folder = folders_of(&linkml_history());
        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], Some("main"), "v0.2.0");
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");

        for page in ["v0.1.0", "v0.2.0", "main"] {
            let html = std::fs::read_to_string(out.path().join(page).join("index.html")).unwrap();
            // The dropdown is present.
            assert!(
                html.contains(r#"id="version-select""#),
                "page {page} missing version-select dropdown"
            );
            // Every cohort member shows up as an option.
            for v in ["v0.1.0", "v0.2.0", "main"] {
                assert!(
                    html.contains(&format!(r#"value="{v}""#)),
                    "page {page} missing option for {v}"
                );
            }
            // The page's own version is the selected one.
            assert!(
                html.contains(&format!(r#"value="{page}" selected"#)),
                "page {page} should have its own version selected; html excerpt did not match"
            );
        }
    }

    #[test]
    fn header_brand_link_defaults_to_parent_current() {
        // The manifest's `site_root_url` defaults to `../current/` —
        // parent-relative within the publish output, symmetric with
        // `url_pattern`'s `../{version}/` default. It points each
        // per-version page's brand link at the canonical current
        // version's docs without making any assumption about a
        // containing parent site.
        let folder = folders_of(&linkml_history());
        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], Some("main"), "v0.2.0");
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");

        for page in ["v0.1.0", "v0.2.0", "main"] {
            let html = std::fs::read_to_string(out.path().join(page).join("index.html")).unwrap();
            assert!(
                html.contains(r#"<a href="../current/" class="site-title""#),
                "page {page} must carry the default parent-relative brand link"
            );
            assert!(
                !html.contains(r#"<a href="/" class="site-title""#),
                "page {page} still has the absolute brand link"
            );
        }
    }

    #[test]
    fn user_supplied_site_root_url_survives_to_rendered_html() {
        // Consumers whose publish output is nested under a parent site
        // (e.g. scimantic-schema lays the publish dir under a book at
        // `<book>/schema/<version>/`) override `site_root_url` in the
        // manifest. The value is emitted verbatim as the brand link.
        let folder = folders_of(&linkml_history());
        let mut cfg =
            make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], Some("main"), "v0.2.0");
        cfg.publishing.as_mut().unwrap().site_root_url = "../../".into();
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");

        for page in ["v0.1.0", "v0.2.0", "main"] {
            let html = std::fs::read_to_string(out.path().join(page).join("index.html")).unwrap();
            assert!(
                html.contains(r#"<a href="../../" class="site-title""#),
                "page {page} must carry the user-supplied brand link"
            );
            assert!(
                !html.contains(r#"<a href="../current/" class="site-title""#),
                "default brand link must not leak when user supplies site_root_url"
            );
        }
    }

    /// `[publishing] site_title` names the site every page belongs to:
    /// the brand link carries it on the own page and every dependency
    /// page alike, one site identity in one place. Absent, each page's
    /// brand falls back to its own schema title, as before.
    #[test]
    fn site_title_brands_every_page_with_the_site_identity() {
        let folder = folders_of(&dependency_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.instances.push(dep_entry());
        cfg.publishing.as_mut().unwrap().site_title = Some("Building Wine".into());
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");

        for page in ["v0.2.0/index.html", "cqa/v0.2.0/index.html"] {
            let html = std::fs::read_to_string(out.path().join(page)).unwrap();
            assert!(
                html.contains(r#"class="site-title">Building Wine</a>"#),
                "page {page} must brand with the site title"
            );
        }
    }

    /// A relative `site_root_url` override is authored against the own
    /// page's version directory. A dependency page's version directory
    /// sits one segment deeper, so its brand link gains one `../` and
    /// both pages' links land on the same site root; an absolute value
    /// — root-relative or carrying a scheme — means the same
    /// destination at any depth and passes through unchanged, and a
    /// URL buried in a query never makes a relative value absolute.
    #[test]
    fn a_dependency_pages_brand_link_escapes_its_extra_depth() {
        let folder = folders_of(&dependency_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.instances.push(dep_entry());
        for (configured, own_expected, dep_expected) in [
            ("../../", "../../", "../../../"),
            (
                "../../?return=https://example.org/",
                "../../?return=https://example.org/",
                "../../../?return=https://example.org/",
            ),
            ("/book/", "/book/", "/book/"),
            (
                "https://example.org/book/",
                "https://example.org/book/",
                "https://example.org/book/",
            ),
        ] {
            cfg.publishing.as_mut().unwrap().site_root_url = configured.into();
            let out = tempfile::tempdir().unwrap();
            publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");
            let own = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();
            assert!(
                own.contains(&format!(r#"<a href="{own_expected}" class="site-title""#)),
                "own page for `{configured}` must emit `{own_expected}`"
            );
            let dep = std::fs::read_to_string(out.path().join("cqa/v0.2.0/index.html")).unwrap();
            assert!(
                dep.contains(&format!(r#"<a href="{dep_expected}" class="site-title""#)),
                "dependency page for `{configured}` must emit `{dep_expected}`"
            );
        }
    }

    fn declared(id: &str, from: &str) -> DeclaredEdition {
        DeclaredEdition {
            id: id.to_string(),
            name: None,
            book: PathBuf::from(format!("book/{id}")),
            from: from.to_string(),
            authoring: false,
        }
    }

    /// The one edition `1`, from `v0.1.0`.
    fn editions_cfg() -> EditionsConfig {
        EditionsConfig {
            output_dir: PathBuf::from("site"),
            toolchain: crate::editions::ToolchainPins::default(),
            editions: vec![declared("1", "v0.1.0")],
        }
    }

    /// With editions, a version's page links back to the book that
    /// covers it, not to the newest book: `schema/v0.1.0/` reaches
    /// `book/1/` and `schema/v0.2.0/` reaches `book/2/`, the edge reaches
    /// the unreleased `book/3/`, and the `current/` copy carries its
    /// version's link.
    #[test]
    fn with_editions_each_version_page_brands_its_own_edition() {
        let folder = folders_of(&linkml_history());
        let mut cfg =
            make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], Some("main"), "v0.2.0");
        cfg.editions = Some(EditionsConfig {
            editions: vec![
                declared("1", "v0.1.0"),
                declared("2", "v0.2.0"),
                declared("3", "v0.3.0"),
            ],
            ..editions_cfg()
        });
        let out = folder.path().join("site/schema");
        publish_folders(folder.path(), &cfg, &out).expect("publish succeeds");

        for (page, brand) in [
            ("v0.1.0", "../../book/1/"),
            ("v0.2.0", "../../book/2/"),
            ("main", "../../book/3/"),
            ("current", "../../book/2/"),
        ] {
            let html = std::fs::read_to_string(out.join(page).join("index.html")).unwrap();
            assert!(
                html.contains(&format!(r#"<a href="{brand}" class="site-title""#)),
                "page {page} must brand its edition `{brand}`; got {:?}",
                brand_of(&html)
            );
        }
    }

    #[test]
    fn a_dependency_page_brands_the_same_edition_one_level_deeper() {
        let folder = folders_of(&dependency_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], Some("main"), "v0.2.0");
        cfg.instances.push(dep_entry());
        cfg.editions = Some(editions_cfg());
        let out = folder.path().join("site/schema");
        publish_folders(folder.path(), &cfg, &out).expect("publish succeeds");

        let own = std::fs::read_to_string(out.join("v0.2.0/index.html")).unwrap();
        assert!(
            own.contains(r#"<a href="../../book/1/" class="site-title""#),
            "own page; got a brand of {:?}",
            brand_of(&own)
        );
        let dep = std::fs::read_to_string(out.join("cqa/v0.2.0/index.html")).unwrap();
        assert!(
            dep.contains(r#"<a href="../../../book/1/" class="site-title""#),
            "dependency page; got a brand of {:?}",
            brand_of(&dep)
        );
    }

    /// The brand spells the edition the way the book's canonical does,
    /// so the two directions name the same directory.
    #[test]
    fn the_brand_spells_the_edition_the_way_its_canonical_does() {
        let folder = folders_of(&linkml_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], Some("main"), "v0.2.0");
        cfg.editions = Some(EditionsConfig {
            editions: vec![declared("rc#2", "v0.1.0")],
            ..editions_cfg()
        });
        let out = folder.path().join("site/schema");
        publish_folders(folder.path(), &cfg, &out).expect("publish succeeds");

        let html = std::fs::read_to_string(out.join("v0.2.0/index.html")).unwrap();
        assert!(
            html.contains(r#"<a href="../../book/rc%232/" class="site-title""#),
            "got a brand of {:?}",
            brand_of(&html)
        );
    }

    /// A config that never went through the publish spec's parse can put
    /// the schema docs outside the site; `publish` checks before it
    /// writes anything.
    #[test]
    fn publish_refuses_editions_the_spec_parse_would_have_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], Some("main"), "v0.2.0");
        cfg.editions = Some(EditionsConfig {
            output_dir: PathBuf::from("elsewhere"),
            ..editions_cfg()
        });
        let out = dir.path().join("elsewhere/schema");

        let err = publish_versioned(dir.path(), &cfg, &out, false).unwrap_err();

        assert!(
            matches!(err, PublishError::SchemaOutsideSite { .. }),
            "expected SchemaOutsideSite, got {err:?}"
        );
        assert!(!out.exists(), "nothing may be written first");
    }

    /// The brand climbs from where the docs actually land, which
    /// `--output-dir` can move, not from the manifest's idea of it; a
    /// deeper directory under the site climbs further.
    #[test]
    fn the_brand_follows_the_actual_output_directory() {
        let folder = folders_of(&linkml_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], Some("main"), "v0.2.0");
        cfg.editions = Some(editions_cfg());
        let out = folder.path().join("site/docs/schema");
        publish_folders(folder.path(), &cfg, &out).expect("publish succeeds");

        let html = std::fs::read_to_string(out.join("v0.2.0/index.html")).unwrap();
        assert!(
            html.contains(r#"<a href="../../../book/1/" class="site-title""#),
            "got a brand of {:?}",
            brand_of(&html)
        );
    }

    /// Published outside the site, or into its `book/`, the pages' brand
    /// links could not reach the book, so the run is refused before it
    /// writes.
    #[test]
    fn an_output_directory_outside_the_site_is_refused_with_editions() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], Some("main"), "v0.2.0");
        cfg.editions = Some(editions_cfg());
        let elsewhere = tempfile::tempdir().unwrap();
        for out in [
            elsewhere.path().join("preview"),
            dir.path().join("site"),
            dir.path().join("site/book/schema"),
        ] {
            let err = publish_versioned(dir.path(), &cfg, &out, false).unwrap_err();

            match err {
                PublishError::OutputOutsideSite { output, site } => {
                    assert_eq!(output, out);
                    assert_eq!(site, dir.path().join("site"));
                }
                other => panic!(
                    "{}: expected OutputOutsideSite, got {other:?}",
                    out.display()
                ),
            }
            assert!(
                !out.join("v0.2.0").exists(),
                "{}: nothing may be written first",
                out.display()
            );
        }
    }

    fn brand_of(html: &str) -> Option<&str> {
        let start = html.find(r#"<a href=""#)? + r#"<a href=""#.len();
        let end = html[start..].find('"')? + start;
        Some(&html[start..end])
    }

    /// A relative `site_root_url` override must climb out of the
    /// version directory: a value that does not begin with `../`
    /// resolves somewhere different on every page, so it is refused at
    /// parse rather than published broken. Root-relative and
    /// scheme-carrying values are absolute and pass.
    #[test]
    fn a_non_climbing_relative_site_root_url_is_refused() {
        let base = r#"[schema]
name = "s"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[publishing]
versions = ["v0.1.0"]
current = "v0.1.0"
site_root_url = "VALUE"
"#;
        for bad in [
            "",
            "./",
            "docs/",
            "index.html",
            "#top",
            "?v=2",
            "docs/v1:latest",
        ] {
            let toml = base.replace("VALUE", bad);
            let err = toml.parse::<PublishConfig>().unwrap_err().to_string();
            assert!(
                err.contains("site_root_url"),
                "`{bad}` must be refused naming the key; got: {err}"
            );
        }
        for good in [
            "../../",
            "../current/",
            "/site/",
            "https://example.org/book/",
            "mailto:owner@example.org",
        ] {
            let toml = base.replace("VALUE", good);
            assert!(
                toml.parse::<PublishConfig>().is_ok(),
                "`{good}` is climbing or absolute and must parse"
            );
        }
    }

    /// A blank `site_title` is no override: the brand falls back to
    /// the schema title rather than rendering a nameless link.
    #[test]
    fn a_blank_site_title_falls_back_to_the_schema_title() {
        let folder = folders_of(&dependency_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.instances.push(dep_entry());
        cfg.publishing.as_mut().unwrap().site_title = Some("   ".into());
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");
        let own = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();
        let brand_at = own.find(r#"class="site-title">"#).expect("brand anchor");
        let text = &own[brand_at + r#"class="site-title">"#.len()..];
        let text = &text[..text.find("</a>").expect("anchor closes")];
        assert!(
            !text.trim().is_empty(),
            "a blank override must not produce a nameless brand link; got {text:?}"
        );
    }

    #[test]
    fn renders_stale_banner_on_non_current_page() {
        // A page rendered for a version other than `current` must
        // surface the "you're viewing X; current is Y" banner with a
        // working link to current/. The current page itself does NOT
        // get the banner.
        //
        // Search for the rendered `<div class="version-banner ...">`
        // rather than the bare class name — the CSS rules in the same
        // template carry the class string regardless of whether the
        // banner is actually rendered.
        let folder = folders_of(&linkml_history());
        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.2.0");
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");

        let stale = std::fs::read_to_string(out.path().join("v0.1.0/index.html")).unwrap();
        assert!(
            stale.contains(r#"<div class="version-banner version-banner-stale""#),
            "v0.1.0 page must render the stale-banner <div>"
        );
        assert!(
            stale.contains("You're viewing v0.1.0"),
            "stale banner must name the viewing version"
        );
        assert!(
            stale.contains("../v0.2.0/"),
            "stale banner link must point at current via parent-relative URL"
        );

        let current = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();
        assert!(
            !current.contains(r#"<div class="version-banner version-banner-stale""#),
            "current page must NOT render the stale banner"
        );
    }

    #[test]
    fn renders_edge_banner_on_edge_page() {
        // Page rendered for the edge ref gets a distinct "edge build
        // from HEAD" banner, not the stale banner.
        let folder = folders_of(&linkml_history());
        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0"], Some("main"), "v0.1.0");
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");

        let edge_html = std::fs::read_to_string(out.path().join("main/index.html")).unwrap();
        assert!(edge_html.contains(r#"<div class="version-banner version-banner-edge""#));
        assert!(edge_html.contains("edge build from HEAD"));
        // The edge page should NOT also carry the stale banner.
        assert!(!edge_html.contains(r#"<div class="version-banner version-banner-stale""#));
    }

    #[test]
    fn edge_from_worktree_reflects_uncommitted_edits() {
        // Committed v0.2.0 says `class: Thing`; we mutate the working
        // tree to add `EdgeOnly` after commit, run publish with the
        // flag, and the edge output must reflect the working tree.
        let repo = make_versioned_linkml_repo();
        // Replace schema.yaml with a version that adds a class only
        // visible in the worktree, NOT in any commit.
        let worktree_only_schema = "id: https://example.org/worktree\n\
             name: fixture_worktree\n\
             version: 0.3.0-wt\n\
             prefixes:\n  schema: https://example.org/\n\
             default_prefix: schema\n\
             classes:\n  Thing:\n    description: a thing\n  WorktreeOnly:\n    description: only on disk\n";
        std::fs::write(repo.path().join("schema.yaml"), worktree_only_schema).unwrap();

        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0"], Some("main"), "v0.1.0");
        let out = tempfile::tempdir().unwrap();
        publish_versioned(repo.path(), &cfg, out.path(), true).expect("publish succeeds");

        let edge_html = std::fs::read_to_string(out.path().join("main/index.html")).unwrap();
        assert!(
            edge_html.contains("WorktreeOnly"),
            "edge build with --edge-from-worktree must reflect the working tree"
        );
    }

    #[test]
    fn edge_from_worktree_off_reads_last_commit_despite_dirty_worktree() {
        // Default behavior (flag off): even with a dirty worktree, the
        // edge build reads from the committed main branch via
        // `git show`. Required for CI reproducibility.
        let repo = make_versioned_linkml_repo();
        std::fs::write(
            repo.path().join("schema.yaml"),
            "id: https://example.org/wt\nname: x\nversion: 0.9.9\nclasses:\n  WorktreeOnly: {}\n",
        )
        .unwrap();

        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0"], Some("main"), "v0.1.0");
        let out = tempfile::tempdir().unwrap();
        publish_versioned(repo.path(), &cfg, out.path(), false).expect("publish succeeds");

        let edge_html = std::fs::read_to_string(out.path().join("main/index.html")).unwrap();
        // The committed main HEAD declares EdgeOnly; the worktree
        // garbage we wrote should not leak through.
        assert!(
            edge_html.contains("EdgeOnly"),
            "default path must reflect committed main, not worktree"
        );
        assert!(
            !edge_html.contains("WorktreeOnly"),
            "default path must NOT reflect dirty worktree"
        );
    }

    #[test]
    fn edge_from_worktree_does_not_affect_tagged_versions() {
        // Tagged versions always come from their git refs. Mutating
        // the working tree must not bleed into v0.1.0's output even
        // when `--edge-from-worktree` is set.
        let repo = make_versioned_linkml_repo();
        std::fs::write(
            repo.path().join("schema.yaml"),
            "id: https://example.org/wt\nname: x\nversion: 0.9.9\nclasses:\n  WorktreeOnly: {}\n",
        )
        .unwrap();

        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], Some("main"), "v0.1.0");
        let out = tempfile::tempdir().unwrap();
        publish_versioned(repo.path(), &cfg, out.path(), true).expect("publish succeeds");

        // v0.1.0 and v0.2.0 must reflect their committed content.
        for ref_ in ["v0.1.0", "v0.2.0"] {
            let html = std::fs::read_to_string(out.path().join(ref_).join("index.html")).unwrap();
            assert!(
                !html.contains("WorktreeOnly"),
                "{ref_} must come from its git ref, not the dirty worktree"
            );
        }
    }

    #[test]
    fn edge_from_worktree_does_not_require_edge_ref_to_resolve() {
        // The edge ref name is just a label for the output subdir when
        // working-tree mode is active — `git rev-parse` on it is
        // unnecessary and could fail (e.g. a developer working on a
        // branch that hasn't been pushed yet). Verify a non-existent
        // edge ref name succeeds when `--edge-from-worktree` is set.
        let repo = make_versioned_linkml_repo();
        let cfg = make_publish_cfg_with_versions(
            vec!["v0.1.0"],
            Some("feature-branch-that-doesnt-exist"),
            "v0.1.0",
        );
        let out = tempfile::tempdir().unwrap();
        publish_versioned(repo.path(), &cfg, out.path(), true).expect("publish succeeds");
        assert!(
            out.path()
                .join("feature-branch-that-doesnt-exist/index.html")
                .is_file(),
            "edge subdir is named by the ref label even when working-tree mode bypasses ref resolution"
        );
    }

    #[test]
    fn dependency_page_config_parses_and_validates() {
        let base = r#"[schema]
name = "s"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[[instances]]
name = "wine-cqa"
data = "data/wine-cqa.yaml"
schema = "cqa"

[publishing]
versions = ["v0.1.0"]
current = "v0.1.0"

[publishing.pages.cqa]
layout = "instances-first"
schema_sections = false
"#;
        let cfg: PublishConfig = base.parse().expect("dependency page config parses");
        assert_eq!(cfg.instances[0].schema.as_deref(), Some("cqa"));
        let pages = &cfg.publishing.as_ref().unwrap().pages;
        assert_eq!(
            pages["cqa"].layout,
            Some(crate::html_writer::PageLayout::InstancesFirst)
        );
        assert_eq!(pages["cqa"].schema_sections, Some(false));

        let orphan = base.replace("[publishing.pages.cqa]", "[publishing.pages.nimbly]");
        let err = orphan.parse::<PublishConfig>().unwrap_err().to_string();
        assert!(
            err.contains("nimbly"),
            "a page for a dependency no entry names is a config error; got: {err}"
        );

        let bad_dir = base.replace(
            "layout = \"instances-first\"",
            "dir = \"../escape\"\nlayout = \"instances-first\"",
        );
        let err = bad_dir.parse::<PublishConfig>().unwrap_err().to_string();
        assert!(
            err.contains("../escape"),
            "a page dir must be a single path segment; got: {err}"
        );

        let reserved = base.replace(
            "layout = \"instances-first\"",
            "dir = \"current\"\nlayout = \"instances-first\"",
        );
        let err = reserved.parse::<PublishConfig>().unwrap_err().to_string();
        assert!(
            err.contains("current"),
            "`current` is the alias, never a page dir; got: {err}"
        );

        let colliding = base.replace(
            "layout = \"instances-first\"",
            "dir = \"v0.1.0\"\nlayout = \"instances-first\"",
        );
        let err = colliding.parse::<PublishConfig>().unwrap_err().to_string();
        assert!(
            err.contains("v0.1.0"),
            "a page dir colliding with a version label is a config error; got: {err}"
        );
    }

    #[test]
    fn default_page_dirs_pass_the_same_validation_as_configured_ones() {
        let base = r#"[schema]
name = "s"
version = "0.1.0"
linkml = "1.7.0"

[files]
main = "schema.yaml"

[[instances]]
name = "records"
data = "data/records.yaml"
schema = "DEP"

[publishing]
versions = ["v0.1.0"]
current = "v0.1.0"
"#;
        for (dep, tell) in [
            ("../escape", "../escape"),
            ("current", "current"),
            ("v0.1.0", "v0.1.0"),
        ] {
            let toml = base.replace("DEP", dep);
            let err = toml.parse::<PublishConfig>().unwrap_err().to_string();
            assert!(
                err.contains(tell),
                "a dependency page's default directory (`{dep}`) must pass the segment \
                 checks even without a [publishing.pages] table; got: {err}"
            );
        }

        let colliding = format!(
            "{}\n[[instances]]\nname = \"more\"\ndata = \"data/more.yaml\"\nschema = \"b\"\n\n[publishing.pages.DEP]\ndir = \"b\"\n",
            base
        )
        .replace("DEP", "a");
        let err = colliding.parse::<PublishConfig>().unwrap_err().to_string();
        assert!(
            err.contains('b'),
            "a configured dir colliding with another dependency's default dir is an error; got: {err}"
        );
    }

    #[test]
    fn a_publish_without_dependency_entries_ignores_a_broken_manifest() {
        let folder = folders_of(&instance_history());
        std::fs::write(folder.path().join("panschema.toml"), "not = valid = toml").unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.instances.push(InstanceEntry {
            name: "catalog".into(),
            data: PathBuf::from("data/instances.yaml"),
            default: true,
            schema: None,
        });
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path())
            .expect("no entry names a dependency, so the manifest is never consulted");
    }

    #[test]
    fn a_broken_manifest_error_names_the_manifest_not_a_version() {
        let folder = folders_of(&dependency_history());
        std::fs::write(folder.path().join("panschema.toml"), "not = valid = toml").unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.instances.push(dep_entry());
        let out = tempfile::tempdir().unwrap();
        let err = publish_folders(folder.path(), &cfg, out.path())
            .expect_err("a dependency entry needs the manifest, and this one is broken");
        let msg = err.to_string();
        assert!(
            msg.contains("panschema.toml") && !msg.contains("generate docs"),
            "the error says the manifest is unreadable, not that a version failed to \
             generate; got: {msg}"
        );
    }

    #[test]
    fn a_stale_alias_from_a_previous_run_is_removed_when_current_leaves_the_page() {
        let folder = folders_of(&dependency_history());
        let out = tempfile::tempdir().unwrap();

        let mut cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.2.0");
        cfg.instances.push(dep_entry());
        publish_folders(folder.path(), &cfg, out.path()).expect("first publish");
        assert!(out.path().join("cqa/current/index.html").exists());

        let mut cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.1.0");
        cfg.instances.push(dep_entry());
        publish_folders(folder.path(), &cfg, out.path()).expect("second publish");
        assert!(
            !out.path().join("cqa/current").exists(),
            "a persistent output tree must not keep serving the previous run's alias \
             after current moved to a ref where the page does not exist"
        );
    }

    #[test]
    fn an_edge_label_matching_a_version_builds_once_with_the_edge_source() {
        let repo = make_repo_with_instance_data();
        std::fs::write(
            repo.path().join("data/instances.yaml"),
            "wines:\n  - id: worktreeWine\n    name: Worktree Wine\n",
        )
        .unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], Some("v0.2.0"), "v0.2.0");
        cfg.instances.push(InstanceEntry {
            name: "catalog".into(),
            data: PathBuf::from("data/instances.yaml"),
            default: true,
            schema: None,
        });
        let out = tempfile::tempdir().unwrap();
        publish_versioned(repo.path(), &cfg, out.path(), true).expect("publish succeeds");
        let page = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();
        assert!(
            page.contains("ind-worktreeWine"),
            "with --edge-from-worktree, the worktree build wins the shared label"
        );
        assert_eq!(
            page.matches(r#"<option value="v0.2.0""#).count(),
            1,
            "a label shared by edge and versions appears once in the dropdown"
        );
    }

    #[test]
    fn a_page_absent_at_current_treats_its_newest_release_as_current() {
        let folder = folders_of(&dependency_history());
        let mut cfg =
            make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], Some("main"), "v0.1.0");
        cfg.instances.push(dep_entry());
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");

        let released = std::fs::read_to_string(out.path().join("cqa/v0.2.0/index.html")).unwrap();
        assert!(
            !released.contains(r#"<div class="version-banner version-banner-stale"#),
            "the released ref stands as the page's current, not the edge build"
        );
        let edge = std::fs::read_to_string(out.path().join("cqa/main/index.html")).unwrap();
        assert!(
            edge.contains(r#"<div class="version-banner version-banner-edge"#),
            "the edge build keeps its edge banner"
        );
        assert!(
            !released.contains(r#"href="../current/""#),
            "a page without a current/ alias must not link to one"
        );
    }

    #[test]
    fn a_ref_with_the_dependency_but_no_data_skips_its_page() {
        let repo = make_repo_with_dependency_data();
        let path = repo.path();
        run(path, &["rm", "--quiet", "data/assessments.yaml"]);
        run(path, &["commit", "-m", "retire the dataset", "--quiet"]);
        run(path, &["tag", "v0.3.0"]);
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0", "v0.3.0"], None, "v0.2.0");
        cfg.instances.push(dep_entry());
        let out = tempfile::tempdir().unwrap();
        publish_versioned(repo.path(), &cfg, out.path(), false).expect("publish succeeds");
        assert!(out.path().join("cqa/v0.2.0/index.html").exists());
        assert!(
            !out.path().join("cqa/v0.3.0").exists(),
            "a ref where the dependency resolves but its data is gone gets no page"
        );
    }

    #[test]
    fn offline_tarballs_refuse_and_name_the_fix() {
        let mut sink: Vec<u8> = Vec::new();
        let err = crate::source::TarballSource::fetch(&OfflineTarballs, "o", "r", "v1", &mut sink)
            .expect_err("publish must never fetch over the network");
        assert!(
            err.to_string().contains("panschema fetch"),
            "the refusal names the fix; got: {err}"
        );
        assert!(sink.is_empty(), "nothing may be written to the cache");
    }

    #[test]
    fn published_pages_link_to_each_other_by_name() {
        let folder = folders_of(&dependency_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.2.0");
        cfg.instances.push(InstanceEntry {
            name: "catalog".into(),
            data: PathBuf::from("data/instances.yaml"),
            default: true,
            schema: None,
        });
        cfg.instances.push(dep_entry());
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");

        let own = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();
        assert!(
            own.contains(r#"href="../cqa/current/""#) && own.contains(">cqa<"),
            "the own page links to the dependency page by name"
        );
        assert!(
            own.contains(r#"aria-current="page""#) && own.contains(">fixture<"),
            "the page marks itself in the nav rather than linking to itself"
        );
        let dep_page = std::fs::read_to_string(out.path().join("cqa/v0.2.0/index.html")).unwrap();
        assert!(
            dep_page.contains(r#"href="../../current/""#) && dep_page.contains(">fixture<"),
            "the dependency page links back to the own page by schema name"
        );
    }

    #[test]
    fn a_sibling_without_an_alias_is_linked_at_its_page_current() {
        let folder = folders_of(&dependency_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.1.0");
        cfg.instances.push(dep_entry());
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");
        let own = std::fs::read_to_string(out.path().join("v0.1.0/index.html")).unwrap();
        assert!(
            own.contains(r#"href="../cqa/v0.2.0/""#),
            "a sibling absent at current is linked at the version standing as its page current"
        );
        assert!(
            !own.contains(r#"href="../cqa/current/""#),
            "no link may point at an alias that does not exist"
        );
    }

    #[test]
    fn a_single_page_site_renders_no_page_nav() {
        let folder = folders_of(&instance_history());
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.instances.push(InstanceEntry {
            name: "catalog".into(),
            data: PathBuf::from("data/instances.yaml"),
            default: true,
            schema: None,
        });
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");
        let own = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();
        assert!(
            !own.contains("page-links"),
            "a site with one page has no other pages to offer"
        );
    }

    #[test]
    fn a_path_dependency_is_never_gated_by_a_stale_lock_entry() {
        // The manifest's parsed source decides whether a pin exists to
        // honor; a leftover `github:` lock entry from before the dep
        // switched to `path:` must not checksum the working tree.
        let folder = folders_of(&dependency_history());
        std::fs::write(
            folder.path().join("panschema.lock"),
            concat!(
                "[[schema]]\n",
                "name = \"cqa\"\n",
                "version = \"0.1.0\"\n",
                "source = \"github:old-owner/cqa\"\n",
                "checksum = \"sha256:0000000000000000000000000000000000000000000000000000000000000000\"\n",
            ),
        )
        .unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], Some("main"), "v0.2.0");
        cfg.instances.push(dep_entry());
        let out = tempfile::tempdir().unwrap();
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");
        assert!(
            out.path().join("cqa/main/index.html").exists(),
            "a path dependency carries no pin, so a stale lock entry cannot gate it"
        );
    }

    #[test]
    fn lockfile_drift_gates_cached_content_for_pinned_sources() {
        use crate::lockfile::{LockEntry, Lockfile, checksum_file, checksum_package};
        use crate::manifest::SchemaDep;
        let pkg = tempfile::tempdir().unwrap();
        let schema_path = pkg.path().join("schema.yaml");
        std::fs::write(&schema_path, "id: https://example.org/c\nname: c\n").unwrap();
        std::fs::write(pkg.path().join("common.yaml"), "name: common\n").unwrap();
        let good = checksum_file(&schema_path).unwrap();
        let good_package = checksum_package(pkg.path()).unwrap();
        let dep_spec = SchemaDep {
            path: None,
            source: Some("github:o/r".into()),
            version: Some("0.1.0".into()),
        };
        let resolved = crate::source::Resolved {
            pkg_dir: pkg.path().to_path_buf(),
            published_name: String::from("pkg"),
            datasets: Vec::new(),
            schema_path: schema_path.clone(),
            version: "0.1.0".into(),
            revision: None,
        };
        let lock = |version: &str, source: &str, checksum: &str| Lockfile {
            entries: vec![LockEntry {
                name: "cqa".into(),
                version: Some(version.into()),
                source: source.into(),
                revision: None,
                checksum: checksum.into(),
                package_checksum: Some(good_package.clone()),
            }],
        };

        assert_eq!(
            lockfile_drift(
                &lock("0.1.0", "github:o/r", &good),
                "cqa",
                &dep_spec,
                &resolved
            ),
            None,
            "an entry agreeing with the manifest and the content passes the gate"
        );

        let drift = lockfile_drift(
            &lock("0.1.0", "github:o/r", "sha256:0000"),
            "cqa",
            &dep_spec,
            &resolved,
        )
        .expect("drifted content is refused");
        assert!(
            drift.contains("sha256:0000") && drift.contains(&good) && drift.contains("cache"),
            "the mismatch names both checksums and blames the cache side; got: {drift}"
        );

        let stale_version = lockfile_drift(
            &lock("0.9.9", "github:o/r", &good),
            "cqa",
            &dep_spec,
            &resolved,
        )
        .expect("a version disagreeing with the manifest is refused");
        assert!(
            stale_version.contains("0.9.9")
                && stale_version.contains("stale")
                && !stale_version.contains("edited cache"),
            "a stale lock is named as stale, never blamed on the cache; got: {stale_version}"
        );

        let stale_source = lockfile_drift(
            &lock("0.1.0", "github:other/r", &good),
            "cqa",
            &dep_spec,
            &resolved,
        )
        .expect("a source disagreeing with the manifest is refused");
        assert!(
            stale_source.contains("github:other/r") && stale_source.contains("github:o/r"),
            "the stale-source message names both specs; got: {stale_source}"
        );

        let other_dep = lock("0.1.0", "github:o/r", "sha256:0000");
        assert_eq!(
            lockfile_drift(&other_dep, "nimbly", &dep_spec, &resolved),
            None,
            "a dependency the lockfile does not record is ungated"
        );

        let mut before_package_checksums = lock("0.1.0", "github:o/r", &good);
        before_package_checksums.entries[0].package_checksum = None;
        std::fs::write(pkg.path().join("common.yaml"), "name: edited\n").unwrap();
        assert_eq!(
            lockfile_drift(&before_package_checksums, "cqa", &dep_spec, &resolved),
            None,
            "a lock entry from before package checksums is gated on the main file alone"
        );

        let package_drift = lockfile_drift(
            &lock("0.1.0", "github:o/r", &good),
            "cqa",
            &dep_spec,
            &resolved,
        )
        .expect("an edited file beside an intact main file is refused");
        let edited_package = checksum_package(pkg.path()).unwrap();
        assert!(
            package_drift.contains(&good_package)
                && package_drift.contains(&edited_package)
                && package_drift.contains("cache"),
            "the mismatch names both package checksums and blames the cache side; got: \
             {package_drift}"
        );
    }

    #[test]
    fn publishing_layout_composes_the_page() {
        let folder = folders_of(&linkml_history());
        let out = tempfile::tempdir().unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.publishing.as_mut().unwrap().layout = crate::html_writer::PageLayout::InstancesFirst;
        cfg.publishing.as_mut().unwrap().schema_sections = false;
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");
        let html = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();
        assert!(
            !html.contains(r#"<section id="classes""#),
            "schema_sections = false omits the schema reference"
        );
        assert!(
            html.contains(r#"<section id="individuals""#),
            "the instance section renders"
        );

        // With the sections kept, the layout key decides the order.
        let out = tempfile::tempdir().unwrap();
        let mut cfg = make_publish_cfg_with_versions(vec!["v0.2.0"], None, "v0.2.0");
        cfg.publishing.as_mut().unwrap().layout = crate::html_writer::PageLayout::InstancesFirst;
        publish_folders(folder.path(), &cfg, out.path()).expect("publish succeeds");
        let html = std::fs::read_to_string(out.path().join("v0.2.0/index.html")).unwrap();
        let individuals = html
            .find(r#"<section id="individuals""#)
            .expect("instance section renders");
        let classes = html
            .find(r#"<section id="classes""#)
            .expect("schema sections render");
        assert!(
            individuals < classes,
            "instances-first leads the published page"
        );
    }

    #[test]
    fn overwrites_existing_current_directory() {
        // Running publish twice in a row should produce the same
        // result — the second run's current/ overwrite must not leak
        // files from an earlier different `current` target.
        let folder = folders_of(&linkml_history());
        let out = tempfile::tempdir().unwrap();

        // First run: current = v0.1.0
        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.1.0");
        publish_folders(folder.path(), &cfg, out.path()).expect("first publish");
        let after_first = std::fs::read(out.path().join("current/index.html")).unwrap();
        let v01 = std::fs::read(out.path().join("v0.1.0/index.html")).unwrap();
        assert_eq!(after_first, v01);

        // Second run with the same dir but current = v0.2.0
        let cfg = make_publish_cfg_with_versions(vec!["v0.1.0", "v0.2.0"], None, "v0.2.0");
        publish_folders(folder.path(), &cfg, out.path()).expect("second publish");
        let after_second = std::fs::read(out.path().join("current/index.html")).unwrap();
        let v02 = std::fs::read(out.path().join("v0.2.0/index.html")).unwrap();
        assert_eq!(after_second, v02);
        // And it's not the v0.1.0 content from the first run.
        assert_ne!(after_second, after_first);
    }

    #[test]
    fn extract_main_at_ref_does_not_mutate_working_tree() {
        // Critical contract: the user's working tree stays as they
        // left it. We change a file in the working tree, extract a
        // *different* version, and assert the working-tree file
        // wasn't touched.
        let repo = make_versioned_fixture_repo();
        let working_tree_file = repo.path().join("schema.yaml");
        let before = std::fs::read_to_string(&working_tree_file).unwrap();
        // Set the working tree to a unique marker.
        std::fs::write(&working_tree_file, "version: wt-marker\n").unwrap();

        let _file = extract_main_at_ref(repo.path(), "v0.1.0", Path::new("schema.yaml")).unwrap();

        let after = std::fs::read_to_string(&working_tree_file).unwrap();
        assert_eq!(after, "version: wt-marker\n");
        // Sanity check that the test is exercising what we think.
        assert_ne!(after, before);
    }

    #[test]
    fn publish_generation_resolves_local_imports() {
        // A published version must render the same resolved schema as
        // `generate`; the per-version generator previously read the root file
        // without resolving `imports:`, so imported elements were dropped.
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("common.yaml"),
            "id: https://example.org/common\nname: common\nclasses:\n  ImportedThing:\n    description: from the imported file\n",
        )
        .unwrap();
        let main = dir.path().join("main.yaml");
        std::fs::write(
            &main,
            "id: https://example.org/main\nname: main\nimports:\n  - common\nclasses:\n  RootThing:\n    description: root\n",
        )
        .unwrap();
        let out = dir.path().join("out");
        let cohort = CohortContext {
            all_versions: vec!["1.0.0".to_string()],
            current: "1.0.0".to_string(),
            edge: None,
            url_pattern: "../{version}/".to_string(),
            site_root_href: "../current/".to_string(),
            edition_brands: None,
            site_title: None,
            label_sources: std::collections::BTreeMap::new(),
            instances_first: false,
            schema_sections: true,
            page_links: Vec::new(),
        };

        generate_html_for_version("1.0.0", &main, &out, &cohort, &[])
            .expect("publish generation should succeed");
        let html = std::fs::read_to_string(out.join("index.html")).expect("index.html");
        assert!(
            html.contains("ImportedThing"),
            "published docs must include imported classes; `ImportedThing` was missing"
        );
    }
}
