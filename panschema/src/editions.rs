//! Book editions: the books an author declares, each covering a span of
//! schema releases.
//!
//! An edition is a book directory on the edge ref. It names the first
//! release it covers, and the next edition's start closes it, so the spans
//! partition the release list `panschema publish` reads (`[publishing]`):
//! the book and the schema docs agree on which edition every version
//! belongs to. The edge belongs to the last edition.
//!
//! Reference: [`docs/features/54-book-editions-as-declared-spans.md`](../../docs/features/54-book-editions-as-declared-spans.md)

use std::path::{Path, PathBuf};

use semver::Version;

use crate::publish::{
    DeclaredEdition, EditionsConfig, PUBLISH_FILENAME, PublishConfig, PublishError,
    PublishingConfig,
};

pub mod toolchain;
pub use toolchain::{
    InstalledToolchain, PinConflict, PluginPin, ToolError, Toolchain, ToolchainPins,
};

/// One edition of the book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edition {
    /// The directory the edition lands in under `book/`.
    pub id: String,
    /// What the switcher and the banner call it.
    pub name: String,
    /// The directory holding its `book.toml`, relative to the publish spec.
    pub book: PathBuf,
    /// The versions in its span, pre-releases among them, oldest first.
    pub versions: Vec<String>,
    /// The version whose schema docs the book describes: its newest
    /// release, or the edge for an unreleased edition.
    pub schema_version: String,
    /// Whether new chapters and listings go into it.
    pub authoring: bool,
}

impl Edition {
    /// Whether the edition covers a release yet. A pre-release is not
    /// one, so an edition holding only those is still unreleased.
    pub fn is_released(&self) -> bool {
        self.release_span().is_some()
    }

    /// The first and the newest release the edition covers, or `None`
    /// while it covers none: the first and the last release in
    /// `versions`, which runs oldest first.
    pub fn release_span(&self) -> Option<(&str, &str)> {
        let mut releases = self
            .versions
            .iter()
            .filter(|tag| crate::publish::release_version(tag).is_some());
        let first = releases.next()?;
        Some((first, releases.next_back().unwrap_or(first)))
    }
}

/// Every declared edition with the releases it covers, and which one is
/// current.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditionPlan {
    /// Newest first.
    pub editions: Vec<Edition>,
    /// The id of the edition the site root serves.
    pub current: String,
    /// The ref every edition builds from, which the newest edition holds.
    pub edge: String,
}

impl EditionPlan {
    /// The edition holding `version`: the span a release falls in, or the
    /// newest edition for the edge. The book's toolbar and the schema
    /// page's brand both ask this, so they agree.
    pub fn edition_of(&self, version: &str) -> Option<&Edition> {
        if version == self.edge {
            return self.editions.first();
        }
        self.editions
            .iter()
            .find(|e| e.versions.iter().any(|v| v == version))
    }

    /// The edition new chapters and listings go into.
    pub fn authoring(&self) -> &Edition {
        self.editions
            .iter()
            .find(|e| e.authoring)
            .expect("a plan marks one edition authoring")
    }

    /// What the toolbar asset of edition `own` is told: every edition in
    /// switcher order with the versions it holds, the current one, and
    /// itself.
    pub fn toolbar_context(&self, own: &str) -> crate::mdbook::EditionsContext {
        crate::mdbook::EditionsContext {
            editions: self
                .editions
                .iter()
                .enumerate()
                .map(|(index, e)| {
                    // The edge belongs to the newest edition, ahead of
                    // its releases. An edge that names one of them is
                    // that version's build, listed once.
                    let edge =
                        (index == 0 && !e.versions.contains(&self.edge)).then_some(&self.edge);
                    crate::mdbook::EditionOption {
                        id: e.id.clone(),
                        name: e.name.clone(),
                        releases: e
                            .release_span()
                            .map(|(first, newest)| (first.to_string(), newest.to_string())),
                        versions: edge
                            .into_iter()
                            .chain(e.versions.iter().rev())
                            .cloned()
                            .collect(),
                    }
                })
                .collect(),
            current: self.current.clone(),
            own: own.to_string(),
        }
    }
}

/// Check `editions` against `[publishing]`, partition its release list
/// among the declared editions, and name the current one.
///
/// Fails when the release list has not been read from the tags it was
/// left to, when the config is refused (`EditionsConfig::check` says
/// why), as `editions_of` does, and when `current` is neither a
/// release nor the edge.
pub fn plan(
    editions: &EditionsConfig,
    publishing: &PublishingConfig,
) -> Result<EditionPlan, PublishError> {
    let (versions, current) = publishing.releases()?;
    let spans = editions.check(publishing)?;
    let edge = publishing
        .edge
        .clone()
        .expect("the check refuses editions without an edge");
    let mut plan = EditionPlan {
        editions: editions_of(&spans, versions, &edge)?,
        current: String::new(),
        edge,
    };
    plan.current = plan
        .edition_of(current)
        .map(|e| e.id.clone())
        .ok_or_else(|| PublishError::InvalidCurrent {
            current: current.to_string(),
            versions: versions.to_vec(),
            edge: publishing.edge.clone(),
        })?;
    Ok(plan)
}

/// A declaration that passed `declared`'s checks, with its start parsed.
pub struct Span<'a> {
    edition: &'a DeclaredEdition,
    start: Version,
}

/// Check the declarations on their own, without a release list, and
/// return them oldest first.
///
/// Fails when there is none, when an id is not one path segment or a
/// `from` not semver, when two share an id (in any letter case, since a
/// case-insensitive filesystem would merge their directories), a start,
/// or a book, and when two are marked authoring.
pub(crate) fn declared(editions: &[DeclaredEdition]) -> Result<Vec<Span<'_>>, PublishError> {
    if editions.is_empty() {
        return Err(PublishError::NoEditionDeclared);
    }
    let mut spans: Vec<Span<'_>> = Vec::with_capacity(editions.len());
    for edition in editions {
        let id = || edition.id.clone();
        if !crate::publish::is_single_path_segment(&edition.id) {
            return Err(crate::publish::not_a_segment("an edition id", &edition.id));
        }
        // A Windows drive-relative path (`C:book`) has a prefix and no
        // root, and joining it to a directory replaces the directory.
        let anchored = edition.book.components().any(|c| {
            matches!(
                c,
                std::path::Component::RootDir | std::path::Component::Prefix(_)
            )
        });
        if anchored {
            return Err(PublishError::EditionBookNotRelative {
                id: id(),
                book: edition.book.clone(),
            });
        }
        let start = crate::publish::tag_semver(&edition.from)
            .map(|(_, version)| release_of(&version))
            .ok_or_else(|| PublishError::EditionFromNotSemver {
                id: id(),
                from: edition.from.clone(),
            })?;
        for seen in &spans {
            let shared = if seen.edition.id.eq_ignore_ascii_case(&edition.id) {
                Some(Shared::Id)
            } else if seen.start == start {
                Some(Shared::Start(start.clone()))
            } else if same_book(&seen.edition.book, &edition.book) {
                Some(Shared::Book(edition.book.clone()))
            } else {
                None
            };
            if let Some(shared) = shared {
                return Err(PublishError::EditionsShare {
                    first: seen.edition.id.clone(),
                    second: id(),
                    shared,
                });
            }
            if seen.edition.authoring && edition.authoring {
                return Err(PublishError::TwoAuthoringEditions {
                    first: seen.edition.id.clone(),
                    second: id(),
                });
            }
        }
        spans.push(Span { edition, start });
    }
    spans.sort_by(|a, b| a.start.cmp(&b.start));
    Ok(spans)
}

/// What two declared editions may not share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shared {
    /// The id, compared in any letter case.
    Id,
    /// The first release covered.
    Start(Version),
    /// The book directory.
    Book(PathBuf),
}

impl std::fmt::Display for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Shared::Id => f.write_str("an id"),
            Shared::Start(start) => write!(f, "the start `{start}`"),
            Shared::Book(book) => write!(f, "the book `{}`", book.display()),
        }
    }
}

/// Whether two book paths name one directory: compared after `.` and
/// `..` drop out, and in any letter case, since a case-insensitive
/// filesystem would read both from one place.
fn same_book(a: &Path, b: &Path) -> bool {
    let spelled = |path: &Path| {
        crate::publish::lexical_components(path)
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect::<Vec<_>>()
    };
    spelled(a) == spelled(b)
}

/// The editions `spans` form over a release list, newest first, without
/// deciding which is current; an edition covering no release describes
/// `edge`.
///
/// Fails when a version does not parse as semver or is listed twice
/// (under one spelling or two), when a release is older than every
/// edition, or when an edition but the last covers no release.
pub(crate) fn editions_of(
    spans: &[Span<'_>],
    versions: &[String],
    edge: &str,
) -> Result<Vec<Edition>, PublishError> {
    let mut held: Vec<Vec<(Version, &str)>> = vec![Vec::new(); spans.len()];
    for tag in versions {
        let (_, version) = crate::publish::tag_semver(tag).ok_or_else(|| {
            PublishError::EditionVersionNotSemver {
                version: tag.clone(),
            }
        })?;
        // A pre-release belongs to the edition of the release it precedes.
        let release = release_of(&version);
        let index = spans
            .iter()
            .rposition(|span| span.start <= release)
            .ok_or_else(|| PublishError::ReleaseBeforeFirstEdition {
                version: tag.clone(),
                edition: spans[0].edition.id.clone(),
                from: spans[0].edition.from.clone(),
            })?;
        if let Some((_, first)) = held[index].iter().find(|(seen, _)| *seen == version) {
            return Err(PublishError::DuplicateVersion {
                first: first.to_string(),
                second: tag.clone(),
            });
        }
        held[index].push((version, tag));
    }

    let last = spans.len() - 1;
    let authoring = authoring_index(spans);
    let mut out = Vec::with_capacity(spans.len());
    for (index, (span, mut tags)) in spans.iter().zip(held).enumerate() {
        tags.sort_by(|a, b| a.0.cmp(&b.0));
        let versions: Vec<String> = tags.iter().map(|(_, tag)| tag.to_string()).collect();
        // A pin never resolves to a pre-release, so the book describes the
        // span's newest release. Without one the edition is unreleased
        // and describes the edge it is built from.
        let released = crate::publish::newest_release(&versions);
        if released.is_none() && index != last {
            return Err(PublishError::EmptyEdition {
                id: span.edition.id.clone(),
            });
        }
        let schema_version = released.unwrap_or_else(|| edge.to_string());
        let decl = span.edition;
        out.push(Edition {
            id: decl.id.clone(),
            name: decl.name.clone().unwrap_or_else(|| decl.id.clone()),
            book: decl.book.clone(),
            versions,
            schema_version,
            authoring: index == authoring,
        });
    }
    out.reverse();
    Ok(out)
}

/// Which of `spans`, oldest first and not empty, is the authoring
/// edition: the one marked, or the last.
fn authoring_index(spans: &[Span<'_>]) -> usize {
    spans
        .iter()
        .position(|s| s.edition.authoring)
        .unwrap_or(spans.len() - 1)
}

/// `version` without its pre-release and build metadata: the release a
/// span boundary is compared on.
fn release_of(version: &Version) -> Version {
    Version::new(version.major, version.minor, version.patch)
}

/// The file a book directory pinned its tools in before
/// `[editions.toolchain]` did.
const SUPERSEDED_TOOLCHAIN_FILE: &str = "toolchain.toml";

/// The site-root file recording which top-level entries the root copy of
/// the current edition wrote, so the next run removes exactly those.
pub const ROOT_LEDGER_FILENAME: &str = ".panschema-editions-root";

/// Why publishing the editions failed.
#[derive(Debug, thiserror::Error)]
pub enum EditionsError {
    #[error(transparent)]
    Publish(#[from] PublishError),
    #[error("`mdbook-panschema editions` requires an [editions] section in {PUBLISH_FILENAME}")]
    MissingEditions,
    #[error("could not read the tree at `{reference}`: {message}")]
    Extract { reference: String, message: String },
    #[error("could not copy the working tree: {0}")]
    WorkingTree(String),
    #[error("edition `{edition}`: there is no `book.toml` in `{}` at the edge", book.display())]
    NoBook { edition: String, book: PathBuf },
    #[error("edition `{edition}`: there is no `book.toml` in `{}`", book.display())]
    NoAuthoringBook { edition: String, book: PathBuf },
    #[error(
        "edition `{edition}`: `{}` is not read; put its pins in [editions.toolchain] of {PUBLISH_FILENAME} and delete it",
        file.display()
    )]
    ToolchainFileNotRead { edition: String, file: PathBuf },
    #[error(
        "edition `{edition}`: its book `{}` lies outside the repository, which is all the edge holds",
        book.display()
    )]
    BookOutsideRepository { edition: String, book: PathBuf },
    #[error("edition `{edition}`: could not install `{tool}` {pin}:\n{output}")]
    ToolchainInstall {
        edition: String,
        tool: String,
        pin: String,
        output: String,
    },
    #[error("edition `{edition}`: `{command}` failed:\n{output}")]
    Install {
        edition: String,
        command: String,
        output: String,
    },
    #[error("edition `{edition}` did not build:\n{output}")]
    Build { edition: String, output: String },
    #[error(
        "the current edition `{edition}` has a top-level `{entry}`, which at the site root {what}"
    )]
    RootCollision {
        edition: String,
        entry: String,
        what: String,
    },
    #[error(
        "the current edition `{edition}` has a top-level entry whose name is not UTF-8 (`{entry}`), which the site cannot serve"
    )]
    RootEntryNotUtf8 { edition: String, entry: String },
    #[error(
        "{ROOT_LEDGER_FILENAME} at the site root names `{entry}`, which {problem}; the site root was not written by `mdbook-panschema editions`, so remove the ledger or the site root and run again"
    )]
    RootLedger { entry: String, problem: String },
    #[error("`{}` is not inside a git repository: {message}", dir.display())]
    NotARepository { dir: PathBuf, message: String },
    #[error("could not use a scratch directory: {0}")]
    Scratch(std::io::Error),
    #[error("could not read {ROOT_LEDGER_FILENAME} at the site root: {0}")]
    LedgerUnreadable(std::io::Error),
    #[error("failed to write the site: {0}")]
    Write(std::io::Error),
}

/// What [`build_editions`] published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditionsReport {
    /// The editions built, and the current one.
    pub plan: EditionPlan,
    /// The site root they were written under.
    pub site: PathBuf,
}

/// Build every edition `cfg` declares and write them under the site root:
/// each at `book/<id>/`, and the current one copied to the root.
///
/// `spec_dir` holds the publish spec and is where git is run; every path
/// in `cfg` is relative to it. The editions build from the edge ref's
/// tree, checked out through a scratch index, so the working tree is never
/// touched. All editions build before anything is written, so a failed
/// edition leaves the previous site in place.
pub fn build_editions(
    spec_dir: &Path,
    cfg: &PublishConfig,
    toolchain: &dyn Toolchain,
) -> Result<EditionsReport, EditionsError> {
    build(spec_dir, cfg, toolchain, false)
}

/// [`build_editions`], or with `edge_from_worktree` the working tree in
/// place of the edge ref's tree: every edition builds from what a commit
/// of everything would hold, untracked files included and ignored ones
/// left out, staged in a scratch index and object store and checked out
/// in a scratch directory, so neither the working tree nor the index is
/// touched. The edge must be named, since the last edition describes
/// it, but need not resolve.
fn build(
    spec_dir: &Path,
    cfg: &PublishConfig,
    toolchain: &dyn Toolchain,
    edge_from_worktree: bool,
) -> Result<EditionsReport, EditionsError> {
    let settled = settle(spec_dir, cfg)?;
    let checkout = check_out(spec_dir, &settled, edge_from_worktree)?;
    build_site(spec_dir, cfg, settled, &checkout, toolchain)
}

/// A publish spec's editions with the release list settled and the plan
/// made.
struct Settled<'a> {
    editions: &'a EditionsConfig,
    publishing: PublishingConfig,
    plan: EditionPlan,
}

/// The files the editions build from, in a scratch directory that also
/// takes the builds.
struct Checkout {
    scratch: tempfile::TempDir,
    /// Each planned edition's book, in plan order, by its path in
    /// [`Checkout::tree`].
    books: Vec<PathBuf>,
}

impl Checkout {
    fn tree(&self) -> PathBuf {
        self.scratch.path().join("tree")
    }
}

/// Settle what `cfg` declares. Git is asked only for a release list left
/// to the tags.
fn settle<'a>(spec_dir: &Path, cfg: &'a PublishConfig) -> Result<Settled<'a>, EditionsError> {
    let editions = cfg
        .editions
        .as_ref()
        .ok_or(EditionsError::MissingEditions)?;
    let listed = cfg
        .publishing
        .as_ref()
        .ok_or(PublishError::EditionsWithoutPublishing)?;
    let publishing = listed.resolve_releases(spec_dir)?;
    // Planning checks the config again: `cfg` need not have come through
    // the publish spec's own parse, and a release list left to the tags
    // was not known to it.
    let plan = plan(editions, &publishing)
        .map_err(|err| crate::publish::hint_if_derived(err, listed, &publishing))?;
    Ok(Settled {
        editions,
        publishing,
        plan,
    })
}

/// Check out the edge's tree, or with `edge_from_worktree` the working
/// tree, and place every planned book in it.
fn check_out(
    spec_dir: &Path,
    settled: &Settled,
    edge_from_worktree: bool,
) -> Result<Checkout, EditionsError> {
    let plan = &settled.plan;
    // Check out from the repo's top level so a book can include files
    // from outside its own directory; the spec's paths then start from
    // its directory inside the checkout.
    let repo_relative = |arg: &str| {
        crate::publish::run_git_capture(spec_dir, &["rev-parse", arg]).map_err(|e| {
            EditionsError::NotARepository {
                dir: spec_dir.to_path_buf(),
                message: e.to_string(),
            }
        })
    };
    let top = spec_dir.join(repo_relative("--show-cdup")?.trim());
    let prefix = repo_relative("--show-prefix")?.trim().to_string();
    // Every book is placed before any is built, so a refused one stops the
    // run before the others spend a build. The checkout holds the
    // repository and nothing above it; a book that climbs out would be
    // read, and written to, somewhere else.
    let books: Vec<PathBuf> = plan
        .editions
        .iter()
        .map(|edition| {
            let in_repo = Path::new(&prefix).join(&edition.book);
            if crate::publish::climbs_out(&in_repo) {
                return Err(EditionsError::BookOutsideRepository {
                    edition: edition.id.clone(),
                    book: edition.book.clone(),
                });
            }
            Ok(in_repo)
        })
        .collect::<Result<_, _>>()?;
    let checkout = Checkout {
        scratch: tempfile::tempdir().map_err(EditionsError::Scratch)?,
        books,
    };
    let (scratch, tree) = (checkout.scratch.path(), checkout.tree());
    if edge_from_worktree {
        // The site is the build's own output: staging it would hash the
        // last run's into the checkout every later run builds from.
        let site = site_in_repo(&prefix, &settled.editions.output_dir);
        extract_working_tree(&top, site.as_deref(), scratch, &tree)
            .map_err(EditionsError::WorkingTree)?;
    } else {
        let commits = crate::publish::resolve_refs(spec_dir, &[plan.edge.as_str()])?;
        extract_tree(&top, &commits[&plan.edge], scratch, &tree).map_err(|message| {
            EditionsError::Extract {
                reference: plan.edge.clone(),
                message,
            }
        })?;
    }
    Ok(checkout)
}

/// Build every planned edition from `checkout` and write the site. Git is
/// not asked for anything.
fn build_site(
    spec_dir: &Path,
    cfg: &PublishConfig,
    settled: Settled,
    checkout: &Checkout,
    toolchain: &dyn Toolchain,
) -> Result<EditionsReport, EditionsError> {
    let Settled {
        editions: editions_cfg,
        publishing,
        plan,
    } = settled;
    let Checkout { scratch, books } = checkout;
    let tree = checkout.tree();
    for (edition, book) in plan.editions.iter().zip(books) {
        if !tree.join(book).join("book.toml").is_file() {
            return Err(EditionsError::NoBook {
                edition: edition.id.clone(),
                book: edition.book.clone(),
            });
        }
        // Pins once lived beside the book. Building past the file would
        // take every tool from `PATH` without saying so.
        if tree.join(book).join(SUPERSEDED_TOOLCHAIN_FILE).is_file() {
            return Err(EditionsError::ToolchainFileNotRead {
                edition: edition.id.clone(),
                file: edition.book.join(SUPERSEDED_TOOLCHAIN_FILE),
            });
        }
    }
    let mut built: Vec<(String, PathBuf)> = Vec::new();
    for (edition, book) in plan.editions.iter().zip(books) {
        let html = build_one(
            edition,
            &plan,
            &tree.join(book),
            cfg,
            &editions_cfg.toolchain,
            toolchain,
            &scratch.path().join("out").join(&edition.id),
        )?;
        built.push((edition.id.clone(), html));
    }

    let site = spec_dir.join(&editions_cfg.output_dir);
    let schema_dir = schema_dir(&publishing, editions_cfg);
    let current = &built
        .iter()
        .find(|(id, _)| *id == plan.current)
        .expect("the plan's current edition was built")
        .1;
    let entries = root_entries(current, &plan.current, &schema_dir)?;
    // The copy at the site root is two directories shallower than the
    // stable path, so its canonicals differ: it is taken from the build
    // before the stable copy gets its own.
    let root_copy = scratch.path().join("root");
    crate::publish::copy_dir_recursive(current, &root_copy).map_err(EditionsError::Scratch)?;
    inject_canonicals(&root_copy, &root_copy, &plan.current, 0).map_err(EditionsError::Scratch)?;
    for (id, html) in &built {
        inject_canonicals(html, html, id, 2).map_err(EditionsError::Scratch)?;
    }
    write_site(&site, &built, &root_copy, &entries, &schema_dir)?;
    Ok(EditionsReport { plan, site })
}

/// Find `panschema-publish.toml` at or above `dir`, then build every
/// edition it declares with `toolchain`. What `mdbook-panschema editions`
/// runs.
pub fn run(dir: &Path, toolchain: &dyn Toolchain) -> anyhow::Result<EditionsReport> {
    run_with(dir, toolchain, false)
}

/// [`run`], or with `edge_from_worktree` every edition built from the
/// working tree in place of the edge ref's tree: what a commit of
/// everything would hold, untracked files included and ignored ones left
/// out, with neither the working tree nor the index touched. The edge
/// must be named but need not resolve. What `mdbook-panschema editions
/// [--edge-from-worktree]` runs, for a dev loop to preview the site as it
/// will publish.
pub fn run_with(
    dir: &Path,
    toolchain: &dyn Toolchain,
    edge_from_worktree: bool,
) -> anyhow::Result<EditionsReport> {
    let (spec_dir, cfg) = crate::mdbook::read_publish_spec(dir)?;
    Ok(build(&spec_dir, &cfg, toolchain, edge_from_worktree)?)
}

/// Find `panschema-publish.toml` at or above `dir` and return the book
/// directory of its authoring edition, the one new chapters and listings
/// go into. What `mdbook-panschema editions --authoring` prints. The spec
/// and the working tree answer on their own, so no tag is read and
/// nothing is built.
///
/// Fails when the directory holds no `book.toml`: a script handed a
/// misspelled path would start a book there.
pub fn authoring_book(dir: &Path) -> anyhow::Result<PathBuf> {
    let (spec_dir, cfg) = crate::mdbook::read_publish_spec(dir)?;
    let editions = cfg
        .editions
        .as_ref()
        .ok_or(EditionsError::MissingEditions)?;
    let spans = declared(&editions.editions)?;
    let authoring = spans[authoring_index(&spans)].edition;
    // One spelling, whatever `dir` and `book` were written as: no `.` or
    // `..`, and the platform's separator throughout.
    let book: PathBuf = crate::publish::lexical_components(&spec_dir.join(&authoring.book))
        .into_iter()
        .collect();
    if !book.join("book.toml").is_file() {
        return Err(EditionsError::NoAuthoringBook {
            edition: authoring.id.clone(),
            book,
        }
        .into());
    }
    Ok(book)
}

/// Install one edition's assets into its book in the checkout and build
/// it into `dest`, returning the directory holding the rendered HTML.
fn build_one(
    edition: &Edition,
    plan: &EditionPlan,
    book_dir: &Path,
    cfg: &PublishConfig,
    pins: &ToolchainPins,
    toolchain: &dyn Toolchain,
    dest: &Path,
) -> Result<PathBuf, EditionsError> {
    let id = || edition.id.clone();
    for plugin in pins.plugins.iter().filter(|p| !p.install.is_empty()) {
        toolchain
            .install_assets(pins, &plugin.name, &plugin.install, book_dir)
            .map_err(|e| {
                tool_error(edition, e, |output| EditionsError::Install {
                    edition: id(),
                    command: format!("{} {}", plugin.name, plugin.install.join(" ")),
                    output,
                })
            })?;
    }
    // The toolbar asset always comes from the running binary: the book's
    // own copy, if it has one, is gitignored anyway. An entry aliasing
    // `current/` is pointed at the version the edition describes, so a
    // reader reaches the schema docs the book was written against, and
    // names the directory every version's docs sit in, so the button
    // can list them all.
    let links: Vec<crate::mdbook::ToolbarLink> = cfg
        .book_link
        .as_ref()
        .filter(|link| link.enabled())
        .map(|link| link.entries())
        .unwrap_or_default()
        .into_iter()
        .map(|entry| {
            let versions_root = entry.versions_root().map(str::to_string);
            let mut link = crate::mdbook::ToolbarLink::from(entry);
            if let Some(root) = versions_root {
                link.schema_path = format!("{root}{}/", edition.schema_version);
                link.versions_root = Some(root);
            }
            link
        })
        .collect();
    let context = plan.toolbar_context(&edition.id);
    crate::mdbook::install_toolbar(book_dir, &links, Some(&context)).map_err(|e| {
        EditionsError::Install {
            edition: id(),
            command: "mdbook-panschema install".to_string(),
            output: format!("{e:#}"),
        }
    })?;
    toolchain.build(pins, book_dir, dest).map_err(|e| {
        tool_error(edition, e, |output| EditionsError::Build {
            edition: id(),
            output,
        })
    })
}

/// A tool's failure as the edition's: an install failure names the tool
/// and its pin; a run failure is whatever the caller makes of its output.
fn tool_error(
    edition: &Edition,
    error: ToolError,
    on_run: impl FnOnce(String) -> EditionsError,
) -> EditionsError {
    match error {
        ToolError::Install { tool, pin, output } => EditionsError::ToolchainInstall {
            edition: edition.id.clone(),
            tool,
            pin,
            output,
        },
        ToolError::Run { output } => on_run(output),
    }
}

/// Check the tree of `commit` out under `dest` through a scratch index in
/// `scratch`, leaving the repo's own index and working tree alone, and make
/// `dest` a repository root of its own. (`git archive` would drop every
/// path a `.gitattributes` marks `export-ignore`, which repos do to keep
/// their docs out of source tarballs.)
fn extract_tree(repo: &Path, commit: &str, scratch: &Path, dest: &Path) -> Result<(), String> {
    let git = ScratchGit::index(scratch);
    git.run(repo, &["read-tree", commit])?;
    check_out_index(repo, &git, dest)
}

/// Check out under `dest` what a commit of everything in `repo`'s working
/// tree would hold, leaving out `exclude` (a path from the repo's top), as
/// [`extract_tree`] checks out a commit. The repo's index is copied to a
/// scratch one and the working tree staged there, into a scratch object
/// store that borrows the repo's objects, so neither the real index nor
/// the object store is written. Starting from the real index keeps the
/// files a sparse checkout leaves off the disk.
fn extract_working_tree(
    repo: &Path,
    exclude: Option<&str>,
    scratch: &Path,
    dest: &Path,
) -> Result<(), String> {
    let paths = crate::publish::run_git_capture(
        repo,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "index",
            "--git-path",
            "objects",
        ],
    )
    .map_err(|e| e.to_string())?;
    let mut lines = paths.lines().map(PathBuf::from);
    let (Some(real_index), Some(real_objects)) = (lines.next(), lines.next()) else {
        return Err(format!(
            "git did not name the index and object store: {paths}"
        ));
    };
    let git = ScratchGit::index_and_objects(scratch, &real_objects).map_err(|e| e.to_string())?;
    // A repository nothing was ever added to has no index yet.
    if real_index.is_file() {
        std::fs::copy(&real_index, &git.index).map_err(|e| e.to_string())?;
    }
    // git refuses a pathspec naming an ignored path, even to exclude it,
    // and `add` leaves an ignored one out anyway.
    let exclude = exclude
        .filter(|path| {
            crate::publish::run_git_capture(repo, &["check-ignore", "-q", path]).is_err()
        })
        .map(|path| format!(":(exclude,literal){path}"));
    let mut add = vec!["add", "--all", "--", "."];
    add.extend(exclude.as_deref());
    git.run(repo, &add)?;
    check_out_index(repo, &git, dest)
}

/// The site as a `/`-separated path from the repository's top, or `None`
/// when it is the top itself or lies outside it, either of which no
/// pathspec can leave out.
fn site_in_repo(prefix: &str, output_dir: &Path) -> Option<String> {
    let site = Path::new(prefix).join(output_dir);
    if crate::publish::climbs_out(&site) {
        return None;
    }
    let parts: Vec<_> = crate::publish::lexical_components(&site)
        .iter()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// git run against a scratch index, and for a working-tree build a scratch
/// object store that reads the repository's objects as alternates.
struct ScratchGit {
    index: PathBuf,
    vars: Vec<(&'static str, std::ffi::OsString)>,
    /// Whether the index came from the repository's, where a sparse
    /// checkout marks the files it leaves off the disk.
    from_real_index: bool,
}

impl ScratchGit {
    fn index(scratch: &Path) -> Self {
        let index = scratch.join("index");
        let vars = vec![("GIT_INDEX_FILE", index.clone().into_os_string())];
        Self {
            index,
            vars,
            from_real_index: false,
        }
    }

    /// The alternate goes in the store's own `info/alternates`, one path to
    /// a line: the environment variable splits on `:`, which a repository's
    /// path may hold.
    fn index_and_objects(scratch: &Path, real_objects: &Path) -> std::io::Result<Self> {
        let objects = scratch.join("objects");
        std::fs::create_dir_all(objects.join("info"))?;
        std::fs::write(
            objects.join("info").join("alternates"),
            format!("{}\n", real_objects.display()),
        )?;
        let mut git = Self::index(scratch);
        git.vars
            .push(("GIT_OBJECT_DIRECTORY", objects.into_os_string()));
        git.from_real_index = true;
        Ok(git)
    }

    fn run(&self, repo: &Path, args: &[&str]) -> Result<String, String> {
        let vars: Vec<(&str, &std::ffi::OsStr)> =
            self.vars.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
        crate::publish::run_git_capture_env(repo, &vars, args).map_err(|e| e.to_string())
    }
}

/// Write every file `git`'s index holds under `dest`, whatever the sparse
/// checkout leaves off the disk included, and make `dest` a repository
/// root of its own.
fn check_out_index(repo: &Path, git: &ScratchGit, dest: &Path) -> Result<(), String> {
    // git creates each file's leading directories by walking the `/`
    // separators in its path, so the checkout directory has to exist
    // first and the prefix has to be spelled with `/`: on Windows the
    // path's own separators are `\`, and git's first `mkdir` would be the
    // whole prefix at once, under a parent that is not there. The prefix
    // must also end in a separator, or git takes it as a filename prefix.
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    make_repository_root(dest)?;
    let dest = dest.to_string_lossy();
    let prefix = format!(
        "--prefix={}/",
        if cfg!(windows) {
            dest.replace('\\', "/")
        } else {
            dest.into_owned()
        }
    );
    let mut checkout = vec!["checkout-index", "--all", &prefix];
    if git.from_real_index {
        checkout.push("--ignore-skip-worktree-bits");
    }
    git.run(repo, &checkout)?;
    Ok(())
}

/// Make `dest` an empty repository, not a link to the real one, so a
/// book's tools that find the repository root by its `.git`
/// (mdbook-listings, for a listing's source path) find the checkout's top
/// and nothing more.
fn make_repository_root(dest: &Path) -> Result<(), String> {
    let init = toolchain::Invocation {
        program: "git".into(),
        args: vec!["init".into(), "--quiet".into(), "--template=".into()],
        cwd: Some(dest.to_path_buf()),
        path_prepend: vec![],
    };
    toolchain::Runner::run(&toolchain::ProcessRunner, &init)
        .map(|_| ())
        .map_err(|e| format!("could not make the checkout a repository: {e}"))
}

/// Percent-encode one URL path segment, leaving raw exactly the
/// characters `encodeURIComponent` leaves raw, so the toolbar asset can
/// spell an edition's label the way its canonical does.
pub(crate) fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The canonical URL of the page at `rel` (its path inside the edition,
/// one segment per component) in `edition`, relative to a copy of the
/// page whose edition root sits `dirs_above` directories below the site
/// root: 2 at the stable path `book/<edition>/`, 0 for the copy at the
/// site root. Relative, so it resolves under any site prefix; every
/// segment percent-encoded, which also keeps `"` and `&` out of the
/// attribute.
fn canonical_href(edition: &str, rel: &[String], dirs_above: usize) -> String {
    let climb = "../".repeat(dirs_above + rel.len().saturating_sub(1));
    let page = rel
        .iter()
        .map(|segment| encode_segment(segment))
        .collect::<Vec<_>>()
        .join("/");
    format!("{climb}book/{}/{page}", encode_segment(edition))
}

/// Where a page's `<head>` tag ends, if it has one. `<header>` is not it.
fn head_end(html: &str) -> Option<usize> {
    html.match_indices("<head").find_map(|(start, _)| {
        let after = html[start + "<head".len()..].chars().next()?;
        if after != '>' && !after.is_whitespace() {
            return None;
        }
        html[start..].find('>').map(|close| start + close + 1)
    })
}

/// Give every page under `dir`, a copy of `edition` whose root is `root`,
/// a canonical link to itself at the edition's stable path. A file with
/// no `<head>` is left alone, and so is the top-level `404.html`: GitHub
/// Pages serves it at whatever depth the missing URL had, where a
/// page-relative link points somewhere different on every miss.
fn inject_canonicals(
    root: &Path,
    dir: &Path,
    edition: &str,
    dirs_above: usize,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            inject_canonicals(root, &path, edition, dirs_above)?;
            continue;
        }
        if path.extension().is_none_or(|ext| ext != "html") {
            continue;
        }
        let rel: Vec<String> = path
            .strip_prefix(root)
            .expect("a page lies under its edition root")
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if rel == ["404.html"] {
            continue;
        }
        let Ok(html) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some(at) = head_end(&html) else {
            continue;
        };
        let href = canonical_href(edition, &rel, dirs_above);
        std::fs::write(
            &path,
            format!(
                r#"{}
<link rel="canonical" href="{href}">{}"#,
                &html[..at],
                &html[at..]
            ),
        )?;
    }
    Ok(())
}

/// The schema docs' directory at the site root, which the root copy may
/// not write over. `[editions]` validation guarantees the docs lie inside
/// the site, so the component exists.
fn schema_dir(
    publishing: &PublishingConfig,
    editions_cfg: &crate::publish::EditionsConfig,
) -> std::ffi::OsString {
    let site = crate::publish::lexical_components(&editions_cfg.output_dir);
    crate::publish::lexical_components(&publishing.output_dir)[site.len()]
        .as_os_str()
        .to_os_string()
}

/// Why `name` may not be an entry of the root copy: it is not one fresh
/// directory name at the site root, or it is a name the site reserves,
/// in any letter case, since a case-insensitive filesystem would merge
/// them.
fn root_entry_problem(name: &str, schema_dir: &std::ffi::OsStr) -> Option<&'static str> {
    if !crate::publish::is_single_path_segment(name) {
        Some("is not a single path segment")
    } else if name.eq_ignore_ascii_case("book") {
        Some("is the editions' `book/` directory")
    } else if std::ffi::OsStr::new(name).eq_ignore_ascii_case(schema_dir) {
        Some("is the schema docs' directory")
    } else if name.eq_ignore_ascii_case(ROOT_LEDGER_FILENAME) {
        Some("is the root ledger")
    } else {
        None
    }
}

/// The current edition's top-level entries, sorted, refusing any the copy
/// at the site root would write over.
fn root_entries(
    current: &Path,
    edition: &str,
    schema_dir: &std::ffi::OsStr,
) -> Result<Vec<String>, EditionsError> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(current).map_err(EditionsError::Scratch)? {
        let name = entry.map_err(EditionsError::Scratch)?.file_name();
        let name = name
            .into_string()
            .map_err(|name| EditionsError::RootEntryNotUtf8 {
                edition: edition.to_string(),
                entry: name.to_string_lossy().into_owned(),
            })?;
        if let Some(what) = root_entry_problem(&name, schema_dir) {
            return Err(EditionsError::RootCollision {
                edition: edition.to_string(),
                entry: name,
                what: what.to_string(),
            });
        }
        entries.push(name);
    }
    entries.sort();
    Ok(entries)
}

/// The entries a previous run's root copy wrote, from the ledger at the
/// site root; none when there is no ledger. Each is gated as a current
/// entry is, since every one is about to be removed.
fn read_ledger(site: &Path, schema_dir: &std::ffi::OsStr) -> Result<Vec<String>, EditionsError> {
    let text = match std::fs::read_to_string(site.join(ROOT_LEDGER_FILENAME)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(EditionsError::LedgerUnreadable(e)),
    };
    let mut entries = Vec::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        if let Some(problem) = root_entry_problem(line, schema_dir) {
            return Err(EditionsError::RootLedger {
                entry: line.to_string(),
                problem: problem.to_string(),
            });
        }
        entries.push(line.to_string());
    }
    Ok(entries)
}

fn write_ledger(site: &Path, entries: &[String]) -> Result<(), EditionsError> {
    let mut text = entries.join("\n");
    text.push('\n');
    std::fs::write(site.join(ROOT_LEDGER_FILENAME), text).map_err(EditionsError::Write)
}

/// Replace `site/book/` with the built editions, and the previous root
/// copy with the current edition's `entries`. The ledger lists both the
/// old and the new entries before any is touched, so a copy that fails
/// part way leaves nothing at the root the next run does not know about.
fn write_site(
    site: &Path,
    built: &[(String, PathBuf)],
    root_copy: &Path,
    entries: &[String],
    schema_dir: &std::ffi::OsStr,
) -> Result<(), EditionsError> {
    std::fs::create_dir_all(site).map_err(EditionsError::Write)?;
    let previous = read_ledger(site, schema_dir)?;
    let union: std::collections::BTreeSet<&String> = previous.iter().chain(entries).collect();
    write_ledger(site, &union.into_iter().cloned().collect::<Vec<_>>())?;

    let book = site.join("book");
    remove_entry(&book).map_err(EditionsError::Write)?;
    for (id, html) in built {
        crate::publish::copy_dir_recursive(html, &book.join(id)).map_err(EditionsError::Write)?;
    }

    for name in &previous {
        remove_entry(&site.join(name)).map_err(EditionsError::Write)?;
    }
    for name in entries {
        let from = root_copy.join(name);
        let to = site.join(name);
        remove_entry(&to).map_err(EditionsError::Write)?;
        if from.is_dir() {
            crate::publish::copy_dir_recursive(&from, &to).map_err(EditionsError::Write)?;
        } else {
            std::fs::copy(&from, &to).map_err(EditionsError::Write)?;
        }
    }
    write_ledger(site, entries)
}

/// Remove a file or directory, if there is one.
fn remove_entry(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        // Nothing there to remove; anything else wrong with the path
        // surfaces from the copy that follows.
        Err(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::publish::tests::edition_toml as edition;

    fn publishing(body: &str) -> PublishingConfig {
        toml::from_str(body).expect("test [publishing] body should parse")
    }

    /// `[[editions.edition]]` tables, parsed without the publish spec's
    /// checks.
    fn editions_config(body: &str) -> EditionsConfig {
        #[derive(serde::Deserialize)]
        struct Spec {
            editions: EditionsConfig,
        }
        toml::from_str::<Spec>(body)
            .expect("test [editions] body should parse")
            .editions
    }

    fn declared_editions(body: &str) -> Vec<DeclaredEdition> {
        editions_config(body).editions
    }

    /// Two editions: `1` from `v0.1.0`, `2` from `v0.3.0`.
    fn two_editions() -> String {
        edition("1", "book/1", "v0.1.0") + &edition("2", "book/2", "v0.3.0")
    }

    fn plan_of(publishing_body: &str, editions_body: &str) -> Result<EditionPlan, PublishError> {
        plan(
            &editions_config(editions_body),
            &publishing(publishing_body),
        )
    }

    fn spans(plan: &EditionPlan) -> Vec<(&str, Vec<&str>)> {
        plan.editions
            .iter()
            .map(|e| {
                (
                    e.id.as_str(),
                    e.versions.iter().map(String::as_str).collect(),
                )
            })
            .collect()
    }

    fn id_of<'a>(plan: &'a EditionPlan, version: &str) -> Option<&'a str> {
        plan.edition_of(version).map(|e| e.id.as_str())
    }

    #[test]
    fn the_site_is_left_out_by_its_path_from_the_top_unless_it_is_the_top_or_outside() {
        for (prefix, output_dir, expected) in [
            ("", "site", Some("site")),
            ("sub/", "site", Some("sub/site")),
            ("sub/", "./out/../site", Some("sub/site")),
            ("sub/", "..", None),
            ("", ".", None),
            ("", "../site", None),
            ("sub/", "../../site", None),
        ] {
            assert_eq!(
                site_in_repo(prefix, Path::new(output_dir)).as_deref(),
                expected,
                "prefix `{prefix}`, output_dir `{output_dir}`"
            );
        }
    }

    #[test]
    fn head_end_is_the_index_after_the_head_tag_and_never_a_header() {
        for (html, end) in [
            ("<html><head></head>", Some(12)),
            ("<html><head lang=\"en\">x", Some(22)),
            ("<html>\n    <head>\n", Some(17)),
            ("<header>x</header><head>", Some(24)),
            ("<header>only</header>", None),
            ("<p>no head</p>", None),
            ("<head", None),
        ] {
            assert_eq!(head_end(html), end, "html: {html:?}");
        }
    }

    /// The asset rebuilds the same spelling with `encodeURIComponent`
    /// to find the page's edition in its canonical, so the two sets of
    /// characters left raw must agree.
    #[test]
    fn encode_segment_spells_as_encodeuricomponent_does() {
        for (raw, encoded) in [
            ("v0.1", "v0.1"),
            ("release candidate", "release%20candidate"),
            ("faq & tips.html", "faq%20%26%20tips.html"),
            ("what?.html", "what%3F.html"),
            ("a-b_c.d!e~f*g'h(i)", "a-b_c.d!e~f*g'h(i)"),
            ("caf\u{e9}", "caf%C3%A9"),
            ("x\"y#z", "x%22y%23z"),
        ] {
            assert_eq!(encode_segment(raw), encoded, "raw: {raw:?}");
        }
    }

    #[test]
    fn plan_refuses_a_release_list_that_has_not_been_read_from_the_tags() {
        // Either field left to the tags is enough: a listed `current`
        // beside a derived `versions` is not a plan of the edge alone.
        for body in [
            "edge = \"main\"",
            "current = \"main\"\nedge = \"main\"",
            "versions = [\"v0.1.0\"]\nedge = \"main\"",
        ] {
            let err = plan_of(body, &two_editions()).unwrap_err();
            assert!(
                matches!(err, PublishError::ReleasesUnresolved),
                "body {body:?}: expected ReleasesUnresolved, got {err:?}"
            );
        }
    }

    #[test]
    fn plan_refuses_a_release_list_without_an_edge_to_build_from() {
        let err = plan_of(
            "versions = [\"v0.1.0\"]\ncurrent = \"v0.1.0\"",
            &edition("1", "book/1", "v0.1.0"),
        )
        .unwrap_err();

        assert!(
            matches!(err, PublishError::EditionsWithoutEdge),
            "expected EditionsWithoutEdge, got {err:?}"
        );
    }

    #[test]
    fn each_release_belongs_to_the_edition_with_the_latest_start_at_or_below_it() {
        let plan = plan_of(
            r#"versions = ["v0.1.0", "v0.1.1", "v0.2.0", "v0.3.0", "v0.3.1"]
               edge = "main"
               current = "v0.3.1""#,
            &two_editions(),
        )
        .unwrap();

        assert_eq!(
            spans(&plan),
            vec![
                ("2", vec!["v0.3.0", "v0.3.1"]),
                ("1", vec!["v0.1.0", "v0.1.1", "v0.2.0"]),
            ]
        );
        assert_eq!(id_of(&plan, "main"), Some("2"), "the edge is the newest's");
    }

    #[test]
    fn the_order_editions_are_declared_in_does_not_matter() {
        let releases = r#"versions = ["v0.1.0", "v0.3.0"]
                          edge = "main"
                          current = "v0.3.0""#;
        let reversed = edition("2", "book/2", "v0.3.0") + &edition("1", "book/1", "v0.1.0");

        assert_eq!(
            plan_of(releases, &reversed).unwrap(),
            plan_of(releases, &two_editions()).unwrap()
        );
    }

    /// `v0.3.0-rc.1` sorts below `v0.3.0` in semver, but it previews the
    /// release the second edition starts at, so it belongs there.
    #[test]
    fn a_pre_release_belongs_to_the_edition_of_the_release_it_precedes() {
        let plan = plan_of(
            r#"versions = ["v0.1.0", "v0.3.0-rc.1"]
               edge = "main"
               current = "v0.1.0""#,
            &two_editions(),
        )
        .unwrap();

        assert_eq!(id_of(&plan, "v0.3.0-rc.1"), Some("2"));
    }

    /// Ordering by version, not by position, is the difference between
    /// linking the span's newest release and whichever tag the author
    /// listed last; a pin never resolves to a pre-release, so a release
    /// wins over a later candidate, and candidates alone leave the
    /// edition unreleased.
    #[test]
    fn an_edition_describes_its_newest_release_by_semver_and_the_edge_while_it_has_none() {
        for (versions, expected, released) in [
            (r#"["v0.1.10", "v0.1.9", "v0.1.2"]"#, "v0.1.10", true),
            (r#"["v0.1.0", "v0.1.1-rc.1"]"#, "v0.1.0", true),
            (r#"["v0.1.0-rc.1", "v0.1.0-rc.2"]"#, "main", false),
        ] {
            let plan = plan_of(
                &format!("versions = {versions}\nedge = \"main\"\ncurrent = \"main\""),
                &edition("1", "book/1", "v0.1.0"),
            )
            .unwrap();
            let only = &plan.editions[0];
            assert_eq!(
                (only.schema_version.as_str(), only.is_released()),
                (expected, released),
                "versions {versions}"
            );
        }
    }

    #[test]
    fn the_last_edition_without_a_release_is_unreleased_and_describes_the_edge() {
        let plan = plan_of(
            r#"versions = ["v0.1.0", "v0.2.0"]
               edge = "main"
               current = "v0.2.0""#,
            &two_editions(),
        )
        .unwrap();

        let second = &plan.editions[0];
        assert_eq!(second.id, "2");
        assert!(!second.is_released(), "got {second:?}");
        assert_eq!(second.schema_version, "main");
        assert!(
            plan.editions[1].is_released(),
            "the first edition covers both releases; got {:?}",
            plan.editions[1]
        );
    }

    /// What the toolbar is told of each edition: what to call it, the
    /// first and the newest release it covers (a pre-release is neither,
    /// at either end), and every version it holds newest first, with the
    /// edge heading the newest edition's unless it names one of them.
    #[test]
    fn the_toolbar_is_told_each_editions_name_releases_and_versions() {
        let plan = plan_of(
            r#"versions = ["v0.1.0", "v0.2.0-rc.1", "v0.2.0", "v0.2.1-rc.1", "v0.3.0-rc.1", "v0.3.0", "v0.4.0-rc.1"]
               edge = "main"
               current = "v0.2.0""#,
            &(edition("1", "book/1", "v0.1.0")
                + "name = \"First edition\"\n"
                + &edition("2", "book/2", "v0.3.0")
                + &edition("3", "book/3", "v0.4.0")),
        )
        .unwrap();

        let context = plan.toolbar_context("2");

        assert_eq!((context.own.as_str(), context.current.as_str()), ("2", "1"));
        let option = |id: &str, name: &str, releases: Option<(&str, &str)>, versions: &[&str]| {
            crate::mdbook::EditionOption {
                id: id.to_string(),
                name: name.to_string(),
                releases: releases.map(|(first, newest)| (first.to_string(), newest.to_string())),
                versions: versions.iter().map(|v| v.to_string()).collect(),
            }
        };
        assert_eq!(
            context.editions,
            [
                option("3", "3", None, &["main", "v0.4.0-rc.1"]),
                option(
                    "2",
                    "2",
                    Some(("v0.3.0", "v0.3.0")),
                    &["v0.3.0", "v0.3.0-rc.1"]
                ),
                option(
                    "1",
                    "First edition",
                    Some(("v0.1.0", "v0.2.0")),
                    &["v0.2.1-rc.1", "v0.2.0", "v0.2.0-rc.1", "v0.1.0"]
                ),
            ]
        );

        let tagged_edge = plan_of(
            r#"versions = ["v0.1.0", "v0.3.0"]
               edge = "v0.3.0"
               current = "v0.3.0""#,
            &two_editions(),
        )
        .unwrap();
        assert_eq!(
            tagged_edge.toolbar_context("2").editions[0].versions,
            ["v0.3.0"],
            "an edge that names a listed version is listed once"
        );
    }

    #[test]
    fn edition_of_finds_the_span_holding_a_version_and_the_newest_edition_for_the_edge() {
        let plan = plan_of(
            r#"versions = ["v0.1.0", "v0.3.0"]
               edge = "main"
               current = "v0.3.0""#,
            &two_editions(),
        )
        .unwrap();

        assert_eq!(id_of(&plan, "v0.1.0"), Some("1"));
        assert_eq!(id_of(&plan, "v0.3.0"), Some("2"));
        assert_eq!(id_of(&plan, "main"), Some("2"));
        assert_eq!(id_of(&plan, "v0.2.0"), None, "an unlisted version");
    }

    #[test]
    fn the_current_edition_is_the_one_holding_current_or_the_newest_for_the_edge() {
        for (current, expected) in [("v0.1.0", "1"), ("v0.3.0", "2"), ("main", "2")] {
            let plan = plan_of(
                &format!(
                    "versions = [\"v0.1.0\", \"v0.3.0\"]\nedge = \"main\"\ncurrent = \"{current}\""
                ),
                &two_editions(),
            )
            .unwrap();
            assert_eq!(plan.current, expected, "current {current}");
        }
    }

    /// `plan` is public, so it can be handed a `[publishing]` that never
    /// went through the publish spec's own validation.
    #[test]
    fn a_current_in_no_edition_is_refused() {
        let err = plan_of(
            r#"versions = ["v0.1.0"]
               edge = "main"
               current = "v0.9.0""#,
            &two_editions(),
        )
        .unwrap_err();

        match err {
            PublishError::InvalidCurrent { current, .. } => assert_eq!(current, "v0.9.0"),
            other => panic!("expected InvalidCurrent, got {other:?}"),
        }
    }

    #[test]
    fn an_edition_is_named_by_its_id_unless_it_has_a_name() {
        let plan = plan_of(
            r#"versions = ["v0.1.0", "v0.3.0"]
               edge = "main"
               current = "v0.3.0""#,
            &(two_editions() + "name = \"Second edition\"\n"),
        )
        .unwrap();

        let names: Vec<(&str, &str)> = plan
            .editions
            .iter()
            .map(|e| (e.id.as_str(), e.name.as_str()))
            .collect();
        assert_eq!(names, vec![("2", "Second edition"), ("1", "1")]);
    }

    #[test]
    fn the_last_edition_is_authoring_unless_another_is_marked() {
        let releases = r#"versions = ["v0.1.0", "v0.3.0"]
                          edge = "main"
                          current = "v0.3.0""#;

        let unmarked = plan_of(releases, &two_editions()).unwrap();
        assert_eq!(unmarked.authoring().id, "2");

        let marked = edition("1", "book/1", "v0.1.0")
            + "authoring = true\n"
            + &edition("2", "book/2", "v0.3.0");
        let marked = plan_of(releases, &marked).unwrap();
        assert_eq!(marked.authoring().id, "1");
        assert_eq!(
            marked.editions.iter().filter(|e| e.authoring).count(),
            1,
            "exactly one edition is authoring; got {:?}",
            marked.editions
        );
    }

    #[test]
    fn two_authoring_editions_are_refused_naming_both() {
        let body = edition("1", "book/1", "v0.1.0")
            + "authoring = true\n"
            + &edition("2", "book/2", "v0.3.0")
            + "authoring = true\n";

        match declared(&declared_editions(&body)).err() {
            Some(PublishError::TwoAuthoringEditions { first, second }) => {
                assert_eq!((first.as_str(), second.as_str()), ("1", "2"))
            }
            other => panic!("expected TwoAuthoringEditions, got {other:?}"),
        }
    }

    /// Declared newest first, so the edition named is the first by start,
    /// not by position.
    #[test]
    fn a_release_older_than_every_edition_is_refused_naming_it_and_the_first_edition() {
        let err = plan_of(
            r#"versions = ["v0.0.9", "v0.1.0"]
               edge = "main"
               current = "v0.1.0""#,
            &(edition("2", "book/2", "v0.3.0") + &edition("1", "book/1", "v0.1.0")),
        )
        .unwrap_err();

        match err {
            PublishError::ReleaseBeforeFirstEdition {
                version,
                edition,
                from,
            } => assert_eq!(
                (version.as_str(), edition.as_str(), from.as_str()),
                ("v0.0.9", "1", "v0.1.0")
            ),
            other => panic!("expected ReleaseBeforeFirstEdition, got {other:?}"),
        }
    }

    /// A pre-release is not a release, so a span holding only one is as
    /// empty as a span holding nothing.
    #[test]
    fn an_edition_before_the_last_that_covers_no_release_is_refused() {
        let three = two_editions() + &edition("3", "book/3", "v0.4.0");

        for versions in [
            r#"["v0.1.0", "v0.4.0"]"#,
            r#"["v0.1.0", "v0.3.0-rc.1", "v0.4.0"]"#,
        ] {
            let err = plan_of(
                &format!("versions = {versions}\nedge = \"main\"\ncurrent = \"v0.4.0\""),
                &three,
            )
            .unwrap_err();

            match err {
                PublishError::EmptyEdition { id } => assert_eq!(id, "2", "versions {versions}"),
                other => panic!("versions {versions}: expected EmptyEdition, got {other:?}"),
            }
        }
    }

    /// A start is compared as a release, so two spellings of one version
    /// are one start; an id or a book in another letter case is the same
    /// directory on a case-insensitive filesystem; a book path is compared
    /// after `.` and a trailing separator drop out.
    #[test]
    fn editions_sharing_an_id_a_start_or_a_book_are_refused_naming_both() {
        let start = Version::new(0, 1, 0);
        for (second, shared) in [
            (edition("a", "book/2", "v0.3.0"), Shared::Id),
            (edition("A", "book/2", "v0.3.0"), Shared::Id),
            (
                edition("b", "book/2", "v0.1.0"),
                Shared::Start(start.clone()),
            ),
            (edition("b", "book/2", "0.1.0"), Shared::Start(start)),
            (
                edition("b", "./book/a/", "v0.3.0"),
                Shared::Book(PathBuf::from("./book/a/")),
            ),
            (
                edition("b", "Book/A", "v0.3.0"),
                Shared::Book(PathBuf::from("Book/A")),
            ),
        ] {
            let body = edition("a", "book/a", "v0.1.0") + &second;
            match declared(&declared_editions(&body)).err() {
                Some(PublishError::EditionsShare {
                    first,
                    second: got,
                    shared: got_shared,
                }) => assert_eq!(
                    (first.as_str(), got, got_shared),
                    ("a", declared_editions(&second)[0].id.clone(), shared),
                    "case:\n{second}"
                ),
                other => panic!("case:\n{second}\nexpected EditionsShare, got {other:?}"),
            }
        }
    }

    #[test]
    fn what_two_editions_share_is_named_with_its_value() {
        for (shared, token) in [
            (Shared::Id, "id"),
            (Shared::Start(Version::new(0, 1, 0)), "0.1.0"),
            (Shared::Book(PathBuf::from("book/a")), "book/a"),
        ] {
            let said = shared.to_string();
            assert!(
                said.contains(token),
                "{shared:?} should name `{token}`; got: {said}"
            );
        }
    }

    /// A book is read from the edge's checkout, never from wherever an
    /// absolute path points, nor a Windows path relative to a drive or to
    /// the current drive's root.
    #[test]
    fn a_book_that_is_not_a_relative_path_is_refused() {
        let books: &[&str] = if cfg!(windows) {
            &["C:\\\\book", "C:book", "\\\\book"]
        } else {
            &["/book"]
        };
        for book in books {
            match declared(&declared_editions(&edition("1", book, "v0.1.0"))).err() {
                Some(PublishError::EditionBookNotRelative { id, .. }) => {
                    assert_eq!(id, "1", "book {book}")
                }
                other => panic!("book {book}: expected EditionBookNotRelative, got {other:?}"),
            }
        }
    }

    #[test]
    fn an_id_that_is_not_one_path_segment_is_refused() {
        for id in ["", ".", "..", "a/b", "a\\\\b"] {
            match declared(&declared_editions(&edition(id, "book/1", "v0.1.0"))).err() {
                Some(PublishError::InvalidSegment { what, value, .. }) => assert_eq!(
                    (what.as_str(), value),
                    ("an edition id", id.replace("\\\\", "\\"))
                ),
                other => panic!("id {id:?}: expected InvalidSegment, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_from_that_is_not_semver_is_refused_naming_the_edition() {
        match declared(&declared_editions(&edition("1", "book/1", "first"))).err() {
            Some(PublishError::EditionFromNotSemver { id, from }) => {
                assert_eq!((id.as_str(), from.as_str()), ("1", "first"))
            }
            other => panic!("expected EditionFromNotSemver, got {other:?}"),
        }
    }

    #[test]
    fn no_declared_edition_is_refused() {
        let err = declared(&[]).err();
        assert!(
            matches!(err, Some(PublishError::NoEditionDeclared)),
            "expected NoEditionDeclared, got {err:?}"
        );
    }

    #[test]
    fn a_version_that_is_not_semver_is_refused_by_name() {
        let err = plan_of(
            r#"versions = ["v0.1.0", "release-2"]
               edge = "main"
               current = "v0.1.0""#,
            &two_editions(),
        )
        .unwrap_err();

        match err {
            PublishError::EditionVersionNotSemver { version } => assert_eq!(version, "release-2"),
            other => panic!("expected EditionVersionNotSemver, got {other:?}"),
        }
    }

    /// Two spellings of one version are one version, and the error names
    /// both so the author can find the pair.
    #[test]
    fn a_version_listed_twice_is_refused_naming_both_spellings() {
        for (versions, pair) in [
            (r#"["v0.1.0", "v0.1.1", "v0.1.0"]"#, ("v0.1.0", "v0.1.0")),
            (r#"["v0.1.0", "v0.1.1", "0.1.0"]"#, ("v0.1.0", "0.1.0")),
        ] {
            let err = plan_of(
                &format!("versions = {versions}\nedge = \"main\"\ncurrent = \"v0.1.1\""),
                &two_editions(),
            )
            .unwrap_err();

            match err {
                PublishError::DuplicateVersion { first, second } => {
                    assert_eq!((first.as_str(), second.as_str()), pair)
                }
                other => panic!("versions {versions}: expected DuplicateVersion, got {other:?}"),
            }
        }
    }
}

#[cfg(test)]
mod build_tests {
    use super::*;
    use crate::publish::tests::{edition_toml as edition, init_repo, run as git, spec_declaring};
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fs;

    /// Builds a book so a test can see what went in: every `src/**/*.md`
    /// becomes the same path ending `.html`, holding the markdown's text,
    /// and `assets.txt` lists the book directory's top-level entries, so the
    /// installs that ran before the build are visible. A chapter holding
    /// `BROKEN` fails the build, and in a book directory named `2` a plugin
    /// named `broken-plugin` fails its install and one named
    /// `uninstallable` cannot be installed, so which edition fails does not
    /// depend on the order they build in.
    #[derive(Default)]
    struct FakeToolchain {
        installs: RefCell<Vec<(String, Vec<String>)>>,
        /// The pins each build was given, in build order.
        builds: RefCell<Vec<ToolchainPins>>,
        /// The repository each build saw above its book; `None` when no
        /// directory above the book holds a `.git`.
        repositories: RefCell<Vec<Option<SeenRepository>>>,
        /// Every file of the checkout each build saw, `.git` aside.
        checkouts: RefCell<Vec<Vec<PathBuf>>>,
    }

    /// What a tool run in a book finds when it looks for the repository.
    #[derive(Debug, PartialEq)]
    struct SeenRepository {
        /// The book's path from the nearest directory above it holding a
        /// `.git`, the search mdbook-listings makes for its provenance
        /// paths.
        book: PathBuf,
        /// Where git, run in that directory, keeps the repository: `.git`
        /// for its own, a path elsewhere for a link to another.
        git_dir: String,
        has_commits: bool,
    }

    impl Toolchain for FakeToolchain {
        fn install_assets(
            &self,
            _pins: &ToolchainPins,
            plugin: &str,
            args: &[String],
            book_dir: &Path,
        ) -> Result<(), ToolError> {
            self.installs
                .borrow_mut()
                .push((plugin.to_string(), args.to_vec()));
            let second = book_dir.ends_with("2");
            if second && plugin == "broken-plugin" {
                return Err(ToolError::Run {
                    output: "broken-plugin: no such asset".to_string(),
                });
            }
            if second && plugin == "uninstallable" {
                return Err(ToolError::Install {
                    tool: plugin.to_string(),
                    pin: "9.9.9".to_string(),
                    output: "error: no such crate".to_string(),
                });
            }
            fs::write(book_dir.join(format!("{plugin}.css")), args.join(" ")).map_err(|e| {
                ToolError::Run {
                    output: e.to_string(),
                }
            })
        }

        fn build(
            &self,
            pins: &ToolchainPins,
            book_dir: &Path,
            dest: &Path,
        ) -> Result<PathBuf, ToolError> {
            self.builds.borrow_mut().push(pins.clone());
            let root = book_dir.ancestors().find(|dir| dir.join(".git").exists());
            if let Some(root) = root {
                self.checkouts.borrow_mut().push(files(root));
            }
            self.repositories.borrow_mut().push(root.map(|root| {
                SeenRepository {
                    book: book_dir.strip_prefix(root).unwrap().to_path_buf(),
                    git_dir: git_out(root, &["rev-parse", "--git-dir"])
                        .trim()
                        .to_string(),
                    has_commits: crate::publish::run_git_capture(
                        root,
                        &["rev-parse", "--verify", "--quiet", "HEAD"],
                    )
                    .is_ok(),
                }
            }));
            render(&book_dir.join("src"), dest).map_err(|output| ToolError::Run { output })?;
            // As mdbook does, the additional assets land beside the pages.
            for entry in fs::read_dir(book_dir).unwrap() {
                let path = entry.unwrap().path();
                if path
                    .extension()
                    .is_some_and(|ext| ext == "js" || ext == "css")
                {
                    fs::copy(&path, dest.join(path.file_name().unwrap())).unwrap();
                }
            }
            let mut entries: Vec<String> = fs::read_dir(book_dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            entries.sort();
            fs::write(dest.join("assets.txt"), entries.join("\n")).unwrap();
            Ok(dest.to_path_buf())
        }
    }

    fn render(src: &Path, dest: &Path) -> Result<(), String> {
        fs::create_dir_all(dest).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap();
            if path.is_dir() {
                render(&path, &dest.join(name))?;
                continue;
            }
            // As mdbook does, anything but a chapter is copied as it is.
            if path.extension().is_none_or(|ext| ext != "md") {
                fs::copy(&path, dest.join(name)).unwrap();
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            if text.contains("BROKEN") {
                return Err(format!("mdbook: cannot render {}", name.to_string_lossy()));
            }
            fs::write(
                dest.join(Path::new(name).with_extension("html")),
                page(&text),
            )
            .unwrap();
        }
        Ok(())
    }

    /// A page shaped the way mdbook writes one: `<head>` on its own line,
    /// the chapter inside `<body>`.
    fn page(body: &str) -> String {
        format!(
            "<!DOCTYPE HTML>\n<html>\n    <head>\n    </head>\n    <body>{body}</body>\n</html>\n"
        )
    }

    /// The chapter text of a page [`page`] wrote.
    fn body(path: impl AsRef<Path>) -> String {
        let text = read(path);
        let start = text.find("<body>").expect("a rendered page has a body") + "<body>".len();
        let end = text
            .find("</body>")
            .expect("a rendered page closes its body");
        text[start..end].to_string()
    }

    fn write_files(dir: &Path, files: &[(&str, &str)]) {
        for (path, contents) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
    }

    /// Write `files` into `repo`, commit them, and tag the commit.
    fn commit(repo: &Path, files: &[(&str, &str)], tag: Option<&str>) {
        write_files(repo, files);
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-m", tag.unwrap_or("wip"), "--quiet"]);
        if let Some(tag) = tag {
            git(repo, &["tag", tag]);
        }
    }

    /// The two edition books as they stand at the edge.
    const EDGE_BOOKS: &[(&str, &str)] = &[
        ("book/1/book.toml", "[book]\ntitle = \"First\"\n"),
        ("book/1/src/chapter.md", "first"),
        ("book/2/book.toml", "[book]\ntitle = \"Second\"\n"),
        ("book/2/src/chapter.md", "second"),
        ("book/2/src/extra.md", "only in the second"),
        ("book/2/src/part/page.md", "only in the second"),
    ];

    /// A repo with two edition books on `main`: `book/1/`, whose chapter
    /// reads `first`, and `book/2/`, whose chapter reads `second` beside an
    /// extra chapter and a directory. The tags `v0.1.0`, `v0.1.1` and
    /// `v0.2.0` hold earlier text (`first at v0.1.1`, and so on), so a page
    /// that reads `first` came from the edge. `site/` is ignored, as a
    /// consumer's would be.
    fn book_repo() -> tempfile::TempDir {
        let repo = init_repo();
        let p = repo.path();
        commit(
            p,
            &[
                (".gitignore", "site/\n"),
                ("book/1/book.toml", "[book]\ntitle = \"First\"\n"),
                ("book/1/src/chapter.md", "first at v0.1.0"),
            ],
            Some("v0.1.0"),
        );
        commit(
            p,
            &[("book/1/src/chapter.md", "first at v0.1.1")],
            Some("v0.1.1"),
        );
        commit(
            p,
            &[
                ("book/2/book.toml", "[book]\ntitle = \"Second\"\n"),
                ("book/2/src/chapter.md", "second at v0.2.0"),
                ("book/2/src/extra.md", "only in the second"),
                ("book/2/src/part/page.md", "only in the second"),
            ],
            Some("v0.2.0"),
        );
        commit(p, EDGE_BOOKS, None);
        repo
    }

    /// A plain folder holding [`EDGE_BOOKS`].
    fn book_folder() -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        write_files(folder.path(), EDGE_BOOKS);
        folder
    }

    /// [`build_editions`] with the `book/` directory of `spec_dir` standing
    /// in for the edge's checkout, so a rule about the site needs no
    /// repository.
    fn build_from_folder(
        spec_dir: &Path,
        cfg: &PublishConfig,
        toolchain: &dyn Toolchain,
    ) -> Result<EditionsReport, EditionsError> {
        let settled = settle(spec_dir, cfg)?;
        let checkout = Checkout {
            scratch: tempfile::tempdir().unwrap(),
            books: settled
                .plan
                .editions
                .iter()
                .map(|edition| edition.book.clone())
                .collect(),
        };
        crate::publish::copy_dir_recursive(&spec_dir.join("book"), &checkout.tree().join("book"))
            .unwrap();
        build_site(spec_dir, cfg, settled, &checkout, toolchain)
    }

    /// The fixture's two editions: `1` from `v0.1.0` and `2` from `v0.2.0`.
    const EDITIONS: &str = "[[editions.edition]]\nid = \"1\"\nbook = \"book/1\"\nfrom = \"v0.1.0\"\n\
                            [[editions.edition]]\nid = \"2\"\nbook = \"book/2\"\nfrom = \"v0.2.0\"\n";

    /// The fixture's publish spec, with `extra` after the editions (a key
    /// of the last edition, or a later table).
    fn spec(current: &str, extra: &str) -> PublishConfig {
        spec_with(
            &format!(
                "versions = [\"v0.1.0\", \"v0.1.1\", \"v0.2.0\"]\n\
                 edge = \"main\"\ncurrent = \"{current}\""
            ),
            &format!("{EDITIONS}{extra}"),
        )
    }

    /// A publish spec with the given `[publishing]` and `[editions]` bodies.
    fn spec_with(publishing: &str, editions: &str) -> PublishConfig {
        spec_declaring(publishing, "", editions)
            .parse()
            .expect("fixture spec should parse")
    }

    fn read(path: impl AsRef<Path>) -> String {
        let path = path.as_ref();
        fs::read_to_string(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
    }

    fn git_out(repo: &Path, args: &[&str]) -> String {
        crate::publish::run_git_capture(repo, args).unwrap()
    }

    /// Every file under `dir` by relative path, `.git` aside.
    fn files(dir: &Path) -> Vec<PathBuf> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.file_name().is_some_and(|name| name == ".git") {
                    continue;
                }
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    out.push(path.strip_prefix(root).unwrap().to_path_buf());
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    /// The editions built from the working tree.
    fn build_from_worktree(
        spec_dir: &Path,
        cfg: &PublishConfig,
        toolchain: &dyn Toolchain,
    ) -> Result<EditionsReport, EditionsError> {
        build(spec_dir, cfg, toolchain, true)
    }

    /// Every file under `dir`, by relative path.
    fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    out.insert(
                        path.strip_prefix(root).unwrap().to_path_buf(),
                        fs::read(&path).unwrap(),
                    );
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(dir, dir, &mut out);
        out
    }

    #[test]
    fn the_releases_come_from_the_tags_when_the_release_list_is_omitted() {
        let repo = book_repo();

        let report = build_editions(
            repo.path(),
            &spec_with("edge = \"main\"", EDITIONS),
            &FakeToolchain::default(),
        )
        .unwrap();

        let planned: Vec<(&str, &[String])> = report
            .plan
            .editions
            .iter()
            .map(|e| (e.id.as_str(), e.versions.as_slice()))
            .collect();
        assert_eq!(
            planned,
            [
                ("2", &["v0.2.0".to_string()][..]),
                ("1", &["v0.1.0".to_string(), "v0.1.1".to_string()][..])
            ]
        );
        assert_eq!(report.plan.current, "2");
    }

    #[test]
    fn every_edition_lands_at_its_id_built_from_the_edge() {
        let repo = book_repo();
        build_editions(repo.path(), &spec("v0.2.0", ""), &FakeToolchain::default()).unwrap();

        let book = repo.path().join("site/book");
        assert_eq!(body(book.join("1/chapter.html")), "first");
        assert_eq!(body(book.join("2/chapter.html")), "second");
    }

    /// The edge ref, not the checkout, is what publishes: an edit nobody
    /// committed is not in the site.
    #[test]
    fn an_uncommitted_edit_is_not_published() {
        let repo = book_repo();
        fs::write(repo.path().join("book/1/src/chapter.md"), "uncommitted").unwrap();

        build_editions(repo.path(), &spec("v0.2.0", ""), &FakeToolchain::default()).unwrap();

        assert_eq!(body(repo.path().join("site/book/1/chapter.html")), "first");
    }

    /// The second edition's book does not exist at `v0.1.1`, so a build
    /// that read the checked-out commit could not have written it.
    #[test]
    fn the_editions_build_from_the_edge_whatever_is_checked_out() {
        let repo = book_repo();
        git(repo.path(), &["checkout", "--quiet", "v0.1.1"]);

        build_editions(repo.path(), &spec("v0.2.0", ""), &FakeToolchain::default()).unwrap();

        let book = repo.path().join("site/book");
        assert_eq!(body(book.join("1/chapter.html")), "first");
        assert_eq!(body(book.join("2/chapter.html")), "second");
    }

    /// A dev loop previews the site as it will publish: every edition and
    /// the root copy read the working tree.
    #[test]
    fn from_the_working_tree_every_edition_reads_its_uncommitted_edits() {
        let repo = book_repo();
        let p = repo.path();
        fs::write(p.join("book/1/src/chapter.md"), "first, edited").unwrap();
        fs::write(p.join("book/2/src/chapter.md"), "second, edited").unwrap();

        build_from_worktree(p, &spec("v0.2.0", ""), &FakeToolchain::default()).unwrap();

        assert_eq!(body(p.join("site/book/1/chapter.html")), "first, edited");
        assert_eq!(body(p.join("site/book/2/chapter.html")), "second, edited");
        assert_eq!(body(p.join("site/chapter.html")), "second, edited");
        let js = read(p.join("site/book/1/schema-link.js"));
        let context = crate::mdbook::baked_json(&js, "editions");
        let switcher: Vec<&serde_json::Value> = context["editions"]
            .as_array()
            .map(|editions| editions.iter().map(|e| &e["id"]).collect())
            .unwrap_or_default();
        assert_eq!(
            (&context["own"], switcher),
            (&"1".into(), vec![&"2".into(), &"1".into()]),
            "edition 1's switcher offers both editions; got {context}"
        );
    }

    /// The preview holds what committing everything would publish.
    #[test]
    fn from_the_working_tree_an_untracked_file_is_built_and_a_deleted_or_ignored_one_is_not() {
        let repo = book_repo();
        let p = repo.path();
        fs::write(p.join("book/2/src/new.md"), "not yet added").unwrap();
        fs::remove_file(p.join("book/2/src/extra.md")).unwrap();
        fs::write(p.join(".gitignore"), "site/\nnotes.md\n").unwrap();
        fs::write(p.join("book/2/src/notes.md"), "ignored").unwrap();

        build_from_worktree(p, &spec("v0.2.0", ""), &FakeToolchain::default()).unwrap();

        let book = p.join("site/book/2");
        let pages: Vec<PathBuf> = snapshot(&book)
            .into_keys()
            .filter(|page| page.extension().is_some_and(|ext| ext == "html"))
            .collect();
        assert_eq!(
            pages,
            ["chapter.html", "new.html", "part/page.html"].map(PathBuf::from)
        );
        assert_eq!(body(book.join("new.html")), "not yet added");
    }

    /// A sparse checkout leaves files off the disk that a commit still
    /// holds.
    #[test]
    fn from_the_working_tree_a_file_off_the_disk_by_skip_worktree_is_built() {
        let repo = book_repo();
        let p = repo.path();
        git(
            p,
            &["update-index", "--skip-worktree", "book/2/src/extra.md"],
        );
        fs::remove_file(p.join("book/2/src/extra.md")).unwrap();

        build_from_worktree(p, &spec("v0.2.0", ""), &FakeToolchain::default()).unwrap();

        assert_eq!(body(p.join("site/book/2/extra.html")), "only in the second");
    }

    /// The site is the build's own output: the last run's, untracked, is
    /// never in the next run's tree, ignored or not, wherever the spec sits.
    #[test]
    fn from_the_working_tree_the_site_is_left_out_of_the_tree() {
        let repo = init_repo();
        let p = repo.path();
        commit(
            p,
            &[
                ("sub/book/book.toml", "[book]\n"),
                ("sub/book/src/chapter.md", "nested"),
            ],
            Some("v0.1.0"),
        );
        let cfg = spec_with(
            "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"",
            &edition("1", "book", "v0.1.0"),
        );
        build_from_worktree(&p.join("sub"), &cfg, &FakeToolchain::default()).unwrap();
        assert!(
            p.join("sub/site/book/1/chapter.html").is_file(),
            "the first run writes the site the second must leave out"
        );

        let toolchain = FakeToolchain::default();
        build_from_worktree(&p.join("sub"), &cfg, &toolchain).unwrap();

        let checkouts = toolchain.checkouts.borrow();
        let files = &checkouts[0];
        assert!(
            files.contains(&PathBuf::from("sub/book/src/chapter.md"))
                && !files.iter().any(|file| file.starts_with("sub/site")),
            "the checkout holds the book and no site: {files:?}"
        );
    }

    #[test]
    fn from_the_working_tree_the_edge_need_not_name_a_ref() {
        let repo = book_repo();
        let cfg = spec_with(
            "versions = [\"v0.1.0\", \"v0.1.1\", \"v0.2.0\"]\n\
             edge = \"not-pushed-yet\"\ncurrent = \"v0.2.0\"",
            EDITIONS,
        );

        build_from_worktree(repo.path(), &cfg, &FakeToolchain::default()).unwrap();

        assert_eq!(body(repo.path().join("site/book/2/chapter.html")), "second");
    }

    /// A watcher on the books would loop if the build rewrote one.
    #[test]
    fn from_the_working_tree_the_working_tree_is_untouched() {
        let repo = book_repo();
        let p = repo.path();
        fs::write(p.join("book/2/src/chapter.md"), "edited").unwrap();
        fs::write(p.join("book/2/src/new.md"), "not yet added").unwrap();
        let books = snapshot(&p.join("book"));
        let status = git_out(p, &["status", "--porcelain"]);
        let objects = git_out(p, &["count-objects"]);

        build_from_worktree(
            p,
            &spec("v0.2.0", "[book_link]\nenabled = true\n"),
            &FakeToolchain::default(),
        )
        .unwrap();

        assert_eq!(snapshot(&p.join("book")), books);
        assert_eq!(git_out(p, &["status", "--porcelain"]), status);
        assert_eq!(
            git_out(p, &["count-objects"]),
            objects,
            "staging writes nothing into the repository's object store"
        );
    }

    #[test]
    fn the_editions_land_under_the_configured_site_root() {
        let folder = book_folder();
        let cfg = spec_with(
            "versions = [\"v0.1.0\", \"v0.1.1\", \"v0.2.0\"]\nedge = \"main\"\n\
             current = \"v0.2.0\"\noutput_dir = \"public/schema\"",
            &format!("output_dir = \"public\"\n{EDITIONS}"),
        );

        let report = build_from_folder(folder.path(), &cfg, &FakeToolchain::default()).unwrap();

        assert_eq!(report.site, folder.path().join("public"));
        assert_eq!(
            body(folder.path().join("public/book/1/chapter.html")),
            "first"
        );
        assert_eq!(body(folder.path().join("public/chapter.html")), "second");
        assert!(
            !folder.path().join("site").exists(),
            "nothing lands in the default"
        );
    }

    /// The refused book is the older edition's, so a check made as each
    /// edition builds would already have built the newer one.
    #[test]
    fn a_book_outside_the_repository_is_refused_before_anything_builds() {
        let repo = book_repo();
        let toolchain = FakeToolchain::default();
        let cfg = spec_with(
            "versions = [\"v0.1.0\", \"v0.2.0\"]\nedge = \"main\"\ncurrent = \"v0.2.0\"",
            &(edition("1", "../elsewhere", "v0.1.0") + &edition("2", "book/2", "v0.2.0")),
        );

        let err = build_editions(repo.path(), &cfg, &toolchain).unwrap_err();

        match err {
            EditionsError::BookOutsideRepository { edition, book } => {
                assert_eq!(
                    (edition.as_str(), book),
                    ("1", PathBuf::from("../elsewhere"))
                )
            }
            other => panic!("expected BookOutsideRepository, got {other:?}"),
        }
        assert!(
            toolchain.installs.borrow().is_empty() && toolchain.builds.borrow().is_empty(),
            "nothing may install or build first"
        );
    }

    #[test]
    fn an_unreleased_last_edition_builds_and_is_current_for_the_edge() {
        let folder = book_folder();
        write_files(
            folder.path(),
            &[
                ("book/3/book.toml", "[book]\n"),
                ("book/3/src/chapter.md", "third"),
            ],
        );
        let cfg = spec_with(
            "versions = [\"v0.1.0\", \"v0.1.1\", \"v0.2.0\"]\nedge = \"main\"\ncurrent = \"main\"",
            &(EDITIONS.to_string() + &edition("3", "book/3", "v0.3.0")),
        );

        let report = build_from_folder(folder.path(), &cfg, &FakeToolchain::default()).unwrap();

        assert_eq!(report.plan.current, "3");
        assert_eq!(
            body(folder.path().join("site/book/3/chapter.html")),
            "third"
        );
        assert_eq!(body(folder.path().join("site/chapter.html")), "third");
    }

    #[test]
    fn the_site_root_serves_a_copy_of_the_current_edition() {
        let folder = book_folder();
        build_from_folder(
            folder.path(),
            &spec("v0.1.0", ""),
            &FakeToolchain::default(),
        )
        .unwrap();

        assert_eq!(body(folder.path().join("site/chapter.html")), "first");
    }

    #[test]
    fn the_schema_docs_already_in_the_site_survive() {
        let folder = book_folder();
        let schema_page = folder.path().join("site/schema/v0.1.0/index.html");
        fs::create_dir_all(schema_page.parent().unwrap()).unwrap();
        fs::write(&schema_page, "schema docs").unwrap();

        build_from_folder(
            folder.path(),
            &spec("v0.2.0", ""),
            &FakeToolchain::default(),
        )
        .unwrap();

        assert_eq!(read(&schema_page), "schema docs");
    }

    #[test]
    fn a_new_current_edition_leaves_nothing_of_the_old_one_at_the_root() {
        let folder = book_folder();
        let toolchain = FakeToolchain::default();
        build_from_folder(folder.path(), &spec("v0.2.0", ""), &toolchain).unwrap();
        assert!(
            folder.path().join("site/extra.html").is_file(),
            "the second edition's extra chapter should be at the root while it is current"
        );

        build_from_folder(folder.path(), &spec("v0.1.0", ""), &toolchain).unwrap();

        assert!(
            !folder.path().join("site/extra.html").exists(),
            "the second edition's extra chapter must leave the root when the first becomes current"
        );
        assert!(
            !folder.path().join("site/part").exists(),
            "the second edition's directory must leave the root when the first becomes current"
        );
        assert_eq!(body(folder.path().join("site/chapter.html")), "first");
    }

    #[test]
    fn a_root_entry_that_would_overwrite_the_schema_docs_or_the_editions_is_refused() {
        for (page, entry) in [
            ("book/2/src/schema/page.md", "schema"),
            ("book/2/src/Schema/page.md", "Schema"),
            ("book/2/src/Book/page.md", "Book"),
            (
                "book/2/src/.panschema-editions-root",
                ".panschema-editions-root",
            ),
        ] {
            let folder = book_folder();
            write_files(folder.path(), &[(page, "collides")]);

            let err =
                build_from_folder(folder.path(), &spec("main", ""), &FakeToolchain::default())
                    .unwrap_err();

            match err {
                EditionsError::RootCollision {
                    edition,
                    entry: got,
                    ..
                } => {
                    assert_eq!(
                        (edition.as_str(), got.as_str()),
                        ("2", entry),
                        "case {page}"
                    )
                }
                other => panic!("case {page}: expected RootCollision, got {other:?}"),
            }
            assert!(
                !folder.path().join("site").exists(),
                "case {page}: nothing may be written before the refusal"
            );
        }
    }

    #[test]
    fn the_working_tree_is_untouched() {
        let repo = book_repo();
        build_editions(
            repo.path(),
            &spec("v0.2.0", "[book_link]\nenabled = true\n"),
            &FakeToolchain::default(),
        )
        .unwrap();

        assert_eq!(git_out(repo.path(), &["status", "--porcelain"]), "");
        assert_eq!(
            git_out(repo.path(), &["worktree", "list", "--porcelain"])
                .matches("worktree ")
                .count(),
            1,
            "no worktree may be registered"
        );
    }

    #[test]
    fn the_toolchains_plugins_install_into_every_edition_before_its_build() {
        let folder = book_folder();
        let toolchain = FakeToolchain::default();
        let cfg = spec(
            "v0.2.0",
            "[editions.toolchain]\nmdbook = \"0.5.2\"\n\
             [[editions.toolchain.plugin]]\nname = \"mdbook-fake\"\nversion = \"1.0.0\"\ninstall = [\"install\", \".\"]\n",
        );

        build_from_folder(folder.path(), &cfg, &toolchain).unwrap();

        for id in ["1", "2"] {
            let assets = read(folder.path().join(format!("site/book/{id}/assets.txt")));
            assert!(
                assets.lines().any(|l| l == "mdbook-fake.css"),
                "edition {id} should have mdbook-fake's assets; got {assets}"
            );
        }
        let install = (
            "mdbook-fake".to_string(),
            vec!["install".to_string(), ".".to_string()],
        );
        assert_eq!(*toolchain.installs.borrow(), vec![install.clone(), install]);
    }

    #[test]
    fn every_edition_builds_with_the_one_toolchain() {
        let folder = book_folder();
        let toolchain = FakeToolchain::default();

        build_from_folder(
            folder.path(),
            &spec("v0.2.0", "[editions.toolchain]\nmdbook = \"0.5.3\"\n"),
            &toolchain,
        )
        .unwrap();

        let mdbooks: Vec<Option<String>> = toolchain
            .builds
            .borrow()
            .iter()
            .map(|pins| pins.mdbook.clone())
            .collect();
        assert_eq!(mdbooks, vec![Some("0.5.3".into()), Some("0.5.3".into())]);
    }

    #[test]
    fn without_a_toolchain_every_edition_builds_with_the_tools_on_path() {
        let folder = book_folder();
        let toolchain = FakeToolchain::default();

        build_from_folder(folder.path(), &spec("v0.2.0", ""), &toolchain).unwrap();

        assert_eq!(
            *toolchain.builds.borrow(),
            vec![ToolchainPins::default(), ToolchainPins::default()]
        );
    }

    /// The switcher needs the asset whether or not the book links to a
    /// schema, and a book whose `book.toml` never wired it gets it wired
    /// in the checkout.
    #[test]
    fn the_toolbar_asset_installs_into_every_edition() {
        let folder = book_folder();
        build_from_folder(
            folder.path(),
            &spec("v0.2.0", ""),
            &FakeToolchain::default(),
        )
        .unwrap();

        for edition in ["1", "2"] {
            let assets = read(
                folder
                    .path()
                    .join(format!("site/book/{edition}/assets.txt")),
            );
            assert!(
                assets.lines().any(|l| l == "schema-link.js"),
                "edition {edition} should have the toolbar asset; got {assets}"
            );
        }
    }

    #[test]
    fn a_failed_build_names_the_edition_and_carries_the_output() {
        let folder = book_folder();
        write_files(folder.path(), &[("book/1/src/chapter.md", "BROKEN")]);

        let err = build_from_folder(
            folder.path(),
            &spec("v0.2.0", ""),
            &FakeToolchain::default(),
        )
        .unwrap_err();

        match err {
            EditionsError::Build { edition, output } => {
                assert_eq!(edition, "1");
                assert!(output.contains("cannot render chapter.md"), "got {output}");
            }
            other => panic!("expected Build, got {other:?}"),
        }
        assert!(
            !folder.path().join("site").exists(),
            "a failed edition must leave the site unwritten"
        );
    }

    #[test]
    fn a_failed_install_names_the_edition_and_command_and_carries_the_output() {
        let folder = book_folder();
        let cfg = spec(
            "v0.2.0",
            "[[editions.toolchain.plugin]]\nname = \"broken-plugin\"\ninstall = [\"install\"]\n",
        );

        let err = build_from_folder(folder.path(), &cfg, &FakeToolchain::default()).unwrap_err();

        match err {
            EditionsError::Install {
                edition,
                command,
                output,
            } => {
                assert_eq!(
                    (edition.as_str(), command.as_str()),
                    ("2", "broken-plugin install")
                );
                assert!(output.contains("no such asset"), "got {output}");
            }
            other => panic!("expected Install, got {other:?}"),
        }
    }

    #[test]
    fn a_tool_that_cannot_be_installed_names_the_edition_tool_and_pin() {
        let folder = book_folder();
        let cfg = spec(
            "v0.2.0",
            "[[editions.toolchain.plugin]]\nname = \"uninstallable\"\nversion = \"9.9.9\"\ninstall = [\"install\"]\n",
        );

        let err = build_from_folder(folder.path(), &cfg, &FakeToolchain::default()).unwrap_err();

        match err {
            EditionsError::ToolchainInstall {
                edition,
                tool,
                pin,
                output,
            } => {
                assert_eq!(
                    (edition.as_str(), tool.as_str(), pin.as_str()),
                    ("2", "uninstallable", "9.9.9")
                );
                assert!(output.contains("no such crate"), "got {output}");
            }
            other => panic!("expected ToolchainInstall, got {other:?}"),
        }
    }

    /// The common layout this guards: the publish spec beside the schema in
    /// `schema/`, the books at the repo root.
    #[test]
    fn a_book_outside_the_specs_directory_is_read_from_the_same_ref() {
        let repo = init_repo();
        commit(
            repo.path(),
            &[
                ("sub/schema.yaml", "id: x"),
                ("book/book.toml", "[book]\n"),
                ("book/src/chapter.md", "beside"),
            ],
            Some("v0.1.0"),
        );
        let cfg = spec_with(
            "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"",
            &edition("1", "../book", "v0.1.0"),
        );

        build_editions(&repo.path().join("sub"), &cfg, &FakeToolchain::default()).unwrap();

        assert_eq!(
            body(repo.path().join("sub/site/book/1/chapter.html")),
            "beside"
        );
    }

    /// The file is the older edition's, which builds last.
    #[test]
    fn a_toolchain_file_beside_a_book_is_refused_before_anything_builds() {
        let folder = book_folder();
        write_files(
            folder.path(),
            &[("book/1/toolchain.toml", "mdbook = \"0.5.2\"\n")],
        );
        let toolchain = FakeToolchain::default();

        let err = build_from_folder(folder.path(), &spec("v0.2.0", ""), &toolchain).unwrap_err();

        match &err {
            EditionsError::ToolchainFileNotRead { edition, file } => assert_eq!(
                (edition.as_str(), file.as_path()),
                ("1", Path::new("book/1/toolchain.toml"))
            ),
            other => panic!("expected ToolchainFileNotRead, got {other:?}"),
        }
        assert!(err.to_string().contains("[editions.toolchain]"), "{err}");
        assert!(
            toolchain.builds.borrow().is_empty(),
            "nothing may build first; built {:?}",
            toolchain.builds.borrow()
        );
    }

    /// The fixture's tags start at `v0.1.0` and the only edition at
    /// `v0.2.0`, with the release list left to the tags.
    #[test]
    fn a_tag_older_than_every_edition_names_the_release_list_as_the_way_out() {
        let repo = book_repo();
        let from_tags = spec_with("edge = \"main\"", &edition("2", "book/2", "v0.2.0"));

        let err = build_editions(repo.path(), &from_tags, &FakeToolchain::default()).unwrap_err();

        assert!(
            matches!(&err, EditionsError::Publish(PublishError::DerivedTag { tag, source })
                if tag == "v0.1.0"
                    && matches!(**source, PublishError::ReleaseBeforeFirstEdition { .. })),
            "expected DerivedTag over ReleaseBeforeFirstEdition, got {err:?}"
        );
    }

    /// The missing book is the older edition's, which builds last.
    #[test]
    fn an_edition_without_a_book_is_refused_before_anything_builds() {
        let folder = book_folder();
        let toolchain = FakeToolchain::default();
        let cfg = spec_with(
            "versions = [\"v0.1.0\", \"v0.2.0\"]\nedge = \"main\"\ncurrent = \"v0.2.0\"",
            &(edition("1", "docs", "v0.1.0") + &edition("2", "book/2", "v0.2.0")),
        );

        let err = build_from_folder(folder.path(), &cfg, &toolchain).unwrap_err();

        match err {
            EditionsError::NoBook { edition, book } => {
                assert_eq!((edition.as_str(), book), ("1", PathBuf::from("docs")))
            }
            other => panic!("expected NoBook, got {other:?}"),
        }
        assert!(
            toolchain.builds.borrow().is_empty(),
            "nothing may build first; built {:?}",
            toolchain.builds.borrow()
        );
    }

    #[test]
    fn a_spec_in_a_subdirectory_reads_its_books_relative_to_itself() {
        let repo = init_repo();
        commit(
            repo.path(),
            &[
                ("sub/book/book.toml", "[book]\n"),
                ("sub/book/src/chapter.md", "nested"),
            ],
            Some("v0.1.0"),
        );
        let cfg = spec_with(
            "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"",
            &edition("1", "book", "v0.1.0"),
        );

        build_editions(&repo.path().join("sub"), &cfg, &FakeToolchain::default()).unwrap();

        assert_eq!(
            body(repo.path().join("sub/site/book/1/chapter.html")),
            "nested"
        );
    }

    /// A book's preprocessors find the repository root by its `.git`, as
    /// mdbook-listings does to show a listing's source from the repo root,
    /// so the checkout's top answers as the repository even when the spec
    /// sits below it. The repository is the checkout's own and empty, so
    /// no tool reaches the real one's index or refs through it.
    #[test]
    fn the_checkout_is_an_empty_repository_of_its_own_to_the_build() {
        let repo = init_repo();
        commit(
            repo.path(),
            &[
                ("sub/book/book.toml", "[book]\n"),
                ("sub/book/src/chapter.md", "nested"),
            ],
            Some("v0.1.0"),
        );
        let cfg = spec_with(
            "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"",
            &edition("1", "book", "v0.1.0"),
        );
        let toolchain = FakeToolchain::default();

        build_editions(&repo.path().join("sub"), &cfg, &toolchain).unwrap();

        assert_eq!(
            *toolchain.repositories.borrow(),
            [Some(SeenRepository {
                book: PathBuf::from("sub").join("book"),
                git_dir: ".git".to_string(),
                has_commits: false,
            })]
        );
    }

    #[test]
    fn two_runs_write_byte_identical_sites() {
        let folder = book_folder();
        let toolchain = FakeToolchain::default();
        build_from_folder(
            folder.path(),
            &spec("v0.2.0", "[book_link]\nenabled = true\n"),
            &toolchain,
        )
        .unwrap();
        let first = snapshot(&folder.path().join("site"));

        build_from_folder(
            folder.path(),
            &spec("v0.2.0", "[book_link]\nenabled = true\n"),
            &toolchain,
        )
        .unwrap();

        assert_eq!(snapshot(&folder.path().join("site")), first);
    }

    #[test]
    fn run_finds_the_publish_spec_above_the_directory_it_is_given() {
        let repo = book_repo();
        fs::write(
            repo.path().join(PUBLISH_FILENAME),
            spec_declaring(
                "versions = [\"v0.1.1\"]\nedge = \"main\"\ncurrent = \"v0.1.1\"",
                "",
                &edition("1", "book/1", "v0.1.0"),
            ),
        )
        .unwrap();

        fs::write(repo.path().join("book/1/src/chapter.md"), "uncommitted").unwrap();
        let dir = repo.path().join("book/1/src");

        let report = run(&dir, &FakeToolchain::default()).unwrap();
        assert_eq!(report.plan.current, "1");
        assert_eq!(body(repo.path().join("site/chapter.html")), "first");

        run_with(&dir, &FakeToolchain::default(), true).unwrap();
        assert_eq!(body(repo.path().join("site/chapter.html")), "uncommitted");
    }

    /// A spec at `dir` declaring editions `3`, `1` and `2` in that order,
    /// each with its book on disk, and `extra` as further keys of `2`,
    /// whose `book` is spelled the long way round.
    fn authoring_fixture(dir: &Path, extra: &str) {
        for book in ["1", "2", "3"] {
            fs::create_dir_all(dir.join("book").join(book)).unwrap();
            fs::write(dir.join("book").join(book).join("book.toml"), "[book]\n").unwrap();
        }
        fs::write(
            dir.join(PUBLISH_FILENAME),
            spec_declaring(
                "edge = \"main\"",
                "",
                &(edition("3", "book/3", "v0.3.0")
                    + &edition("1", "book/1", "v0.1.0")
                    + &edition("2", "book/x/../2", "v0.2.0")
                    + extra),
            ),
        )
        .unwrap();
    }

    /// The authoring edition is the one marked, or the last by `from`,
    /// and its book directory comes back in one spelling. The spec and
    /// the working tree answer alone: the release list here is left to
    /// tags, and the directory is not a repository.
    #[test]
    fn the_authoring_book_is_the_marked_editions_or_the_last_ones_from_the_spec_alone() {
        let dir = tempfile::tempdir().unwrap();
        let book = |id: &str| dir.path().join("book").join(id);

        authoring_fixture(dir.path(), "");
        assert_eq!(
            authoring_book(&dir.path().join("book/1"))
                .unwrap()
                .as_os_str(),
            book("3").as_os_str(),
            "unmarked, the edition with the latest `from`, found from below the spec"
        );

        authoring_fixture(dir.path(), "authoring = true\n");
        assert_eq!(
            authoring_book(dir.path()).unwrap().as_os_str(),
            book("2").as_os_str(),
            "the marked edition, its `..` resolved"
        );
    }

    #[test]
    fn an_authoring_book_that_cannot_be_answered_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let err = format!("{:#}", authoring_book(dir.path()).unwrap_err());
        assert!(
            err.contains(&format!("no {PUBLISH_FILENAME} found"))
                && err.contains(&dir.path().display().to_string()),
            "no spec at or above the directory, which is named; got: {err}"
        );

        fs::write(dir.path().join(PUBLISH_FILENAME), "[schema\n").unwrap();
        let err = authoring_book(dir.path()).unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<PublishError>(),
                Some(PublishError::Parse(_))
            ),
            "expected the parse's error, got: {err:#}"
        );

        fs::write(
            dir.path().join(PUBLISH_FILENAME),
            "[schema]\nname = \"x\"\nversion = \"0.1.0\"\nlinkml = \"1.7.0\"\n\
             [files]\nmain = \"schema.yaml\"\n",
        )
        .unwrap();
        let err = authoring_book(dir.path()).unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<EditionsError>(),
                Some(EditionsError::MissingEditions)
            ),
            "expected MissingEditions, got: {err:#}"
        );

        authoring_fixture(dir.path(), "");
        fs::remove_file(dir.path().join("book/3/book.toml")).unwrap();
        match authoring_book(dir.path()).unwrap_err().downcast_ref() {
            Some(EditionsError::NoAuthoringBook { edition, book }) => assert_eq!(
                (edition.as_str(), book),
                ("3", &dir.path().join("book").join("3"))
            ),
            other => panic!("expected NoAuthoringBook, got {other:?}"),
        }
    }

    /// A ledger line is trusted with a `remove_dir_all`, so a ledger that
    /// something else wrote (or a merge mangled) is refused before any of
    /// it is acted on.
    #[test]
    fn a_ledger_naming_anything_outside_the_root_copy_is_refused() {
        for (line, problem_word) in [
            ("..", "segment"),
            ("a/b", "segment"),
            ("schema", "schema docs"),
            ("Book", "book/"),
            (".panschema-editions-root", "ledger"),
        ] {
            let folder = book_folder();
            let site = folder.path().join("site");
            let schema_page = site.join("schema/v0.1.0/index.html");
            fs::create_dir_all(schema_page.parent().unwrap()).unwrap();
            fs::write(&schema_page, "schema docs").unwrap();
            let sibling = folder.path().join("keep.txt");
            fs::write(&sibling, "outside the site").unwrap();
            fs::write(site.join(ROOT_LEDGER_FILENAME), format!("{line}\n")).unwrap();

            let err = build_from_folder(
                folder.path(),
                &spec("v0.2.0", ""),
                &FakeToolchain::default(),
            )
            .unwrap_err();

            match err {
                EditionsError::RootLedger { entry, problem } => {
                    assert_eq!(entry, line);
                    assert!(
                        problem.contains(problem_word),
                        "line `{line}`: the problem should mention {problem_word}; got {problem}"
                    );
                }
                other => panic!("line `{line}`: expected RootLedger, got {other:?}"),
            }
            assert!(
                schema_page.is_file(),
                "line `{line}`: the schema docs must survive"
            );
            assert!(
                sibling.is_file(),
                "line `{line}`: nothing outside the site may go"
            );
            assert!(
                !site.join("book").exists(),
                "line `{line}`: a refused ledger must stop the run before the editions are written"
            );
        }
    }

    /// The copy is recorded before it starts, so a copy that fails part
    /// way leaves nothing at the root the next run does not know about.
    /// `part` is made unremovable by permission, so this needs a user the
    /// permission binds, which a CI runner is.
    #[cfg(unix)]
    #[test]
    fn an_interrupted_root_copy_is_still_recorded_for_the_next_run() {
        use std::os::unix::fs::PermissionsExt;
        let folder = book_folder();
        let toolchain = FakeToolchain::default();
        let site = folder.path().join("site");
        // The second edition's root entries copy in name order:
        // chapter.html, extra.html, then part, which cannot be replaced.
        let blocker = site.join("part");
        fs::create_dir_all(&blocker).unwrap();
        fs::write(blocker.join("x"), "").unwrap();
        fs::set_permissions(&blocker, fs::Permissions::from_mode(0o000)).unwrap();

        let result = build_from_folder(folder.path(), &spec("v0.2.0", ""), &toolchain);
        fs::set_permissions(&blocker, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(
            matches!(result, Err(EditionsError::Write(_))),
            "an unremovable root entry should fail the write; got {result:?}"
        );
        assert!(
            site.join("extra.html").is_file(),
            "the entries before the failure were already written"
        );
        build_from_folder(folder.path(), &spec("v0.1.0", ""), &toolchain).unwrap();
        assert!(
            !site.join("extra.html").exists(),
            "the interrupted copy's entries must leave the root with the next run"
        );
    }

    /// `git archive` drops every path `.gitattributes` marks `export-ignore`,
    /// which a repo does to keep its docs out of source tarballs; an
    /// edition must still have them.
    #[test]
    fn a_path_marked_export_ignore_is_still_in_its_edition() {
        let repo = book_repo();
        commit(
            repo.path(),
            &[(".gitattributes", "book/2/src/extra.md export-ignore\n")],
            None,
        );

        build_editions(repo.path(), &spec("v0.2.0", ""), &FakeToolchain::default()).unwrap();

        assert_eq!(
            body(repo.path().join("site/book/2/extra.html")),
            "only in the second"
        );
    }

    /// A config built without going through the publish spec's own
    /// parse can place the schema docs anywhere; the checks run here too,
    /// before any edition builds.
    #[test]
    fn an_unvalidated_config_is_checked_before_anything_builds() {
        let dir = tempfile::tempdir().unwrap();
        let cfg: PublishConfig = toml::from_str(&format!(
            "[schema]\nname = \"x\"\nversion = \"0.2.0\"\nlinkml = \"1.7.0\"\n\
             [files]\nmain = \"schema.yaml\"\n\
             [publishing]\nversions = [\"v0.1.1\"]\nedge = \"main\"\ncurrent = \"v0.1.1\"\noutput_dir = \"site\"\n\
             [editions]\noutput_dir = \"site\"\n{EDITIONS}"
        ))
        .unwrap();
        let toolchain = FakeToolchain::default();

        let err = build_editions(dir.path(), &cfg, &toolchain).unwrap_err();

        assert!(
            matches!(
                err,
                EditionsError::Publish(PublishError::SchemaOutsideSite { .. })
            ),
            "expected SchemaOutsideSite, got {err:?}"
        );
        assert!(
            toolchain.builds.borrow().is_empty(),
            "nothing may build first"
        );
    }

    /// A name the site cannot serve is refused rather than recorded in
    /// the ledger as something else. Only Linux lets a test create one.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_root_entry_whose_name_is_not_utf8_is_refused() {
        use std::os::unix::ffi::OsStrExt;
        let folder = book_folder();
        fs::write(
            folder
                .path()
                .join("book/2/src")
                .join(std::ffi::OsStr::from_bytes(b"caf\xe9.png")),
            "",
        )
        .unwrap();

        let err = build_from_folder(folder.path(), &spec("main", ""), &FakeToolchain::default())
            .unwrap_err();

        match err {
            EditionsError::RootEntryNotUtf8 { edition, entry } => {
                assert_eq!(edition, "2");
                assert!(entry.starts_with("caf"), "got {entry}");
            }
            other => panic!("expected RootEntryNotUtf8, got {other:?}"),
        }
    }

    #[test]
    fn a_stray_file_named_book_at_the_site_root_is_replaced() {
        let folder = book_folder();
        fs::create_dir_all(folder.path().join("site")).unwrap();
        fs::write(folder.path().join("site/book"), "not a directory").unwrap();

        build_from_folder(
            folder.path(),
            &spec("v0.2.0", ""),
            &FakeToolchain::default(),
        )
        .unwrap();

        assert_eq!(
            body(folder.path().join("site/book/2/chapter.html")),
            "second"
        );
    }

    #[test]
    fn a_spec_outside_a_repository_says_so() {
        let dir = tempfile::tempdir().unwrap();

        let err =
            build_editions(dir.path(), &spec("v0.2.0", ""), &FakeToolchain::default()).unwrap_err();

        match err {
            EditionsError::NotARepository { dir: got, .. } => assert_eq!(got, dir.path()),
            other => panic!("expected NotARepository, got {other:?}"),
        }
    }

    #[test]
    fn a_ledger_that_cannot_be_read_is_refused_not_ignored() {
        let folder = book_folder();
        fs::create_dir_all(folder.path().join("site").join(ROOT_LEDGER_FILENAME)).unwrap();

        let err = build_from_folder(
            folder.path(),
            &spec("v0.2.0", ""),
            &FakeToolchain::default(),
        )
        .unwrap_err();

        assert!(
            matches!(err, EditionsError::LedgerUnreadable(_)),
            "a directory where the ledger should be is an error, not an absent ledger; got {err:?}"
        );
    }

    fn canonical(path: impl AsRef<Path>) -> String {
        let text = read(path);
        let start = text
            .find(r#"<link rel="canonical" href=""#)
            .expect("a page carries a canonical link")
            + r#"<link rel="canonical" href=""#.len();
        let end = text[start..].find('"').unwrap() + start;
        text[start..end].to_string()
    }

    #[test]
    fn every_page_carries_a_canonical_to_its_stable_path() {
        let folder = book_folder();
        build_from_folder(
            folder.path(),
            &spec("v0.2.0", ""),
            &FakeToolchain::default(),
        )
        .unwrap();

        let book = folder.path().join("site/book");
        assert_eq!(
            canonical(book.join("1/chapter.html")),
            "../../book/1/chapter.html"
        );
        assert_eq!(
            canonical(book.join("2/part/page.html")),
            "../../../book/2/part/page.html"
        );
    }

    /// The root copy is two directories shallower, so its canonicals are
    /// the one place its bytes differ from the stable copy's.
    #[test]
    fn the_root_copys_canonicals_point_at_the_stable_path() {
        let folder = book_folder();
        build_from_folder(
            folder.path(),
            &spec("v0.2.0", ""),
            &FakeToolchain::default(),
        )
        .unwrap();

        let site = folder.path().join("site");
        assert_eq!(canonical(site.join("chapter.html")), "book/2/chapter.html");
        assert_eq!(
            canonical(site.join("part/page.html")),
            "../book/2/part/page.html"
        );
    }

    #[test]
    fn a_page_without_a_head_is_copied_as_it_is() {
        let folder = book_folder();
        write_files(
            folder.path(),
            &[("book/2/src/raw.html", "<p>no head here</p>")],
        );

        build_from_folder(folder.path(), &spec("main", ""), &FakeToolchain::default()).unwrap();

        assert_eq!(
            read(folder.path().join("site/book/2/raw.html")),
            "<p>no head here</p>"
        );
        assert_eq!(
            read(folder.path().join("site/raw.html")),
            "<p>no head here</p>"
        );
    }

    /// The reader of an edition reaches the schema docs for the newest
    /// release it covers, not whatever `current/` aliases today.
    #[test]
    fn the_schema_link_points_at_the_newest_release_the_edition_covers() {
        let folder = book_folder();
        let links = "[[book_link]]\nschema_path = \"schema/current/\"\nlabel = \"Schema\"\n\
                     [[book_link]]\nschema_path = \"schema/cqa/current/\"\nlabel = \"CQ&A\"\n\
                     [[book_link]]\nschema_path = \"current/\"\nlabel = \"At the root\"\n\
                     [[book_link]]\nschema_path = \"docs/model/\"\nlabel = \"Model\"\n\
                     [[book_link]]\nschema_path = \"docs/concurrent/\"\nlabel = \"Not an alias\"\n";
        build_from_folder(
            folder.path(),
            &spec("v0.2.0", links),
            &FakeToolchain::default(),
        )
        .unwrap();

        let baked_links = |edition: &str| {
            let asset = folder.path().join("site/book").join(edition);
            crate::mdbook::baked_json(&read(asset.join("schema-link.js")), "links")
        };
        assert_eq!(
            baked_links("1"),
            serde_json::json!([
                {"schemaPath": "schema/v0.1.1/", "label": "Schema", "versionsRoot": "schema/"},
                {"schemaPath": "schema/cqa/v0.1.1/", "label": "CQ&A", "versionsRoot": "schema/cqa/"},
                {"schemaPath": "v0.1.1/", "label": "At the root", "versionsRoot": ""},
                {"schemaPath": "docs/model/", "label": "Model"},
                {"schemaPath": "docs/concurrent/", "label": "Not an alias"},
            ]),
            "an alias links the edition's newest release and says where every version's \
             docs live; a path that names no version is kept as written"
        );
        assert_eq!(baked_links("2")[0]["schemaPath"], "schema/v0.2.0/");
    }

    #[test]
    fn an_unreleased_edition_links_the_edge_build() {
        let folder = book_folder();
        write_files(
            folder.path(),
            &[
                ("book/3/book.toml", "[book]\n"),
                ("book/3/src/chapter.md", "third"),
            ],
        );
        let editions = EDITIONS.to_string()
            + &edition("3", "book/3", "v0.3.0")
            + "[[book_link]]\nschema_path = \"schema/current/\"\nlabel = \"Schema\"\n";
        let cfg = spec_with(
            "versions = [\"v0.1.0\", \"v0.2.0\"]\nedge = \"main\"\ncurrent = \"v0.2.0\"",
            &editions,
        );

        build_from_folder(folder.path(), &cfg, &FakeToolchain::default()).unwrap();

        let third = read(folder.path().join("site/book/3/schema-link.js"));
        assert!(
            third.contains(r#""schemaPath":"schema/main/""#),
            "got:\n{third}"
        );
        assert_eq!(
            baked(folder.path().join("site/book/3/schema-link.js"))["editions"][0],
            serde_json::json!({
                "id": "3",
                "name": "3",
                "releases": null,
                "versions": ["main"],
            }),
            "the toolbar is told it covers no release and holds the edge"
        );
    }

    /// The editions context the build baked into a toolbar asset.
    fn baked(asset: impl AsRef<Path>) -> serde_json::Value {
        crate::mdbook::baked_json(&read(asset), "editions")
    }

    #[test]
    fn the_baked_editions_name_the_pages_own_edition_and_the_current_one() {
        let folder = book_folder();
        build_from_folder(
            folder.path(),
            &spec("v0.2.0", ""),
            &FakeToolchain::default(),
        )
        .unwrap();

        assert_eq!(
            baked(folder.path().join("site/book/1/schema-link.js")),
            serde_json::json!({
                "editions": [
                    {
                        "id": "2",
                        "name": "2",
                        "releases": ["v0.2.0", "v0.2.0"],
                        "versions": ["main", "v0.2.0"],
                    },
                    {
                        "id": "1",
                        "name": "1",
                        "releases": ["v0.1.0", "v0.1.1"],
                        "versions": ["v0.1.1", "v0.1.0"],
                    },
                ],
                "current": "2",
                "own": "1",
            })
        );
    }

    /// A chapter's file name and an edition's id both land in a URL, so
    /// each segment is percent-encoded, which also keeps `"` and `&` out
    /// of the attribute. `#` starts a URL fragment, which is exactly the
    /// case.
    #[test]
    fn a_canonical_percent_encodes_the_page_and_the_edition() {
        let folder = book_folder();
        write_files(folder.path(), &[("book/1/src/faq & tips.md", "spaced")]);
        let cfg = spec_with(
            "versions = [\"v0.1.0\"]\nedge = \"main\"\ncurrent = \"v0.1.0\"",
            &edition("rc#2", "book/1", "v0.1.0"),
        );

        build_from_folder(folder.path(), &cfg, &FakeToolchain::default()).unwrap();

        assert_eq!(
            canonical(folder.path().join("site/book/rc#2/faq & tips.html")),
            "../../book/rc%232/faq%20%26%20tips.html"
        );
    }

    /// GitHub Pages serves the root copy's `404.html` at whatever depth the
    /// missing URL had, so a page-relative canonical would point somewhere
    /// different on every miss.
    #[test]
    fn the_404_page_gets_no_canonical() {
        let folder = book_folder();
        write_files(folder.path(), &[("book/2/src/404.md", "missing")]);

        build_from_folder(folder.path(), &spec("main", ""), &FakeToolchain::default()).unwrap();

        for page in ["site/book/2/404.html", "site/404.html"] {
            let text = read(folder.path().join(page));
            assert!(
                !text.contains("canonical"),
                "{page} must carry no canonical; got:\n{text}"
            );
        }
        assert_eq!(
            canonical(folder.path().join("site/chapter.html")),
            "book/2/chapter.html",
            "the other pages still get theirs"
        );
    }

    #[test]
    fn a_spec_without_editions_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cfg: PublishConfig =
            "[schema]\nname = \"x\"\nversion = \"0.1.0\"\nlinkml = \"1.7.0\"\n\
                                  [files]\nmain = \"schema.yaml\"\n\
                                  [publishing]\nversions = [\"v0.1.0\"]\ncurrent = \"v0.1.0\"\n"
                .parse()
                .unwrap();

        let err = build_editions(dir.path(), &cfg, &FakeToolchain::default()).unwrap_err();

        assert!(
            matches!(err, EditionsError::MissingEditions),
            "expected MissingEditions, got {err:?}"
        );
    }
}
