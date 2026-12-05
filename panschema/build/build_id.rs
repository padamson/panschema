//! Shared by `build.rs` and the integration tests, so its decisions are
//! tested without running git.

/// What the binary is built from, relative to this crate's directory. An
/// edit under any of them, or a file git does not ignore and does not
/// track, marks the build `-dirty`. Each is watched, so the mark comes with
/// the edit or the new file and goes with its revert or commit. The viz
/// crate's sources count, since the embedded bundle is built from them.
pub const SOURCES: &[&str] = &[
    "Cargo.toml",
    "build.rs",
    "build",
    "src",
    "templates",
    "../Cargo.toml",
    "../Cargo.lock",
    "../panschema-model/Cargo.toml",
    "../panschema-model/src",
    "../panschema-viz/Cargo.toml",
    "../panschema-viz/src",
];

/// Where the build's source came from, as far as git can tell.
pub enum Source<'a> {
    /// A packaged copy (crates.io, `cargo vendor` of a registry crate),
    /// which the release job publishes from its tag.
    Packaged,
    /// No commit to name: a source tree without git (a ZIP download, a
    /// vendored git dependency), or a checkout git could not read.
    Unknown,
    /// HEAD, by its short `sha`; `dirty` when [`SOURCES`] differ from it,
    /// and the full names of the `refs` that point at it.
    Commit {
        sha: &'a str,
        dirty: bool,
        refs: &'a [&'a str],
    },
}

/// The version `--version` prints. Bare only for the release: a packaged
/// copy, or a clean tree at a commit tagged `v<version>`. Anything else
/// names its commit, or says it is unknown.
pub fn build_id(version: &str, source: &Source) -> String {
    match source {
        Source::Packaged => version.to_string(),
        Source::Unknown => format!("{version} (commit unknown)"),
        Source::Commit {
            sha, dirty: true, ..
        } => format!("{version} ({sha}-dirty)"),
        Source::Commit { sha, refs, .. } => {
            if refs.iter().any(|name| is_release_tag(name, version)) {
                version.to_string()
            } else {
                format!("{version} ({sha})")
            }
        }
    }
}

/// `refs/tags/v<version>`, or that tag under a remote's namespace, where
/// cargo keeps the tag a git dependency was asked for
/// (`refs/remotes/origin/tags/v<version>`). cargo gives a branch named
/// `tags/v<version>` the same name, so this repository has none.
fn is_release_tag(name: &str, version: &str) -> bool {
    let tag = format!("tags/v{version}");
    name.strip_prefix("refs/").is_some_and(|name| {
        name == tag
            || name
                .strip_prefix("remotes/")
                .and_then(|name| name.split_once('/'))
                .is_some_and(|(_, name)| name == tag)
    })
}

/// The names of the refs that a `git ls-remote` `listing` shows pointing at
/// `head`, a full object id. An annotated tag points at it through the
/// `^{}` line that peels it.
pub fn refs_at<'a>(listing: &'a str, head: &str) -> Vec<&'a str> {
    listing
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(id, _)| *id == head)
        .map(|(_, name)| name.strip_suffix("^{}").unwrap_or(name))
        .collect()
}

/// The `git rev-parse` arguments whose answer [`ref_watches`] reads, in
/// the order it reads them: the common directory, then each path HEAD,
/// the refs, and the release tag `v<version>` live at, and the branch's
/// ref file unless HEAD is detached (`branch` empty). `--git-path`
/// resolves each in a worktree too, relative to the directory git runs in.
/// `reftable` there is the worktree's own stack; branches and tags go to
/// the common directory's, hence `--git-common-dir`.
pub fn ref_query(version: &str, branch: &str) -> Vec<String> {
    let mut query = vec!["rev-parse".to_string(), "--git-common-dir".to_string()];
    let release_tag = format!("refs/tags/v{version}");
    let paths = [
        "HEAD",
        "packed-refs",
        "reftable",
        "refs/heads",
        "refs/tags",
        release_tag.as_str(),
    ];
    for path in paths
        .into_iter()
        .chain((!branch.is_empty()).then_some(branch))
    {
        query.extend(["--git-path".to_string(), path.to_string()]);
    }
    query
}

/// The paths to re-run on, from git's answer to [`ref_query`]. `None`
/// when the answer is short, which means git did not run.
///
/// The release tag and the branch are each watched as their own loose ref
/// file while it exists, and as the directory it will be written under
/// while it does not (the tag is not made yet, or the ref is packed). Paths
/// that do not exist are dropped, since cargo re-runs on every build for
/// one.
pub fn ref_watches(resolved: &[&str], exists: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    let [
        common,
        head,
        packed,
        reftable,
        heads_dir,
        tags_dir,
        tag_file,
        branch_file @ ..,
    ] = resolved
    else {
        return None;
    };
    let loose_or = |file: &str, dir: &str| {
        if exists(file) {
            file.to_string()
        } else {
            dir.to_string()
        }
    };
    let mut watch = vec![
        head.to_string(),
        packed.to_string(),
        reftable.to_string(),
        format!("{common}/reftable"),
        loose_or(tag_file, tags_dir),
    ];
    if let [branch_file] = branch_file {
        watch.push(loose_or(branch_file, heads_dir));
    }
    watch.retain(|path| exists(path));
    watch.sort();
    watch.dedup();
    Some(watch)
}
