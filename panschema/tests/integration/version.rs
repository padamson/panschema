//! What `--version` prints: the decision `build.rs` makes from what git
//! reports, unit-tested without git, and the built binary checked against
//! git itself.

#[path = "../../build/build_id.rs"]
mod build_id;
#[path = "../../src/git_location.rs"]
mod git_location;

use build_id::{Source, build_id, ref_query, ref_watches, refs_at};
use std::path::Path;
use std::process::Command;

/// What a clean tree at a commit with `refs` pointing at it prints.
fn at(refs: &[&str]) -> String {
    build_id(
        "0.1.0",
        &Source::Commit {
            sha: "abc1234",
            dirty: false,
            refs,
        },
    )
}

#[test]
fn a_packaged_copy_prints_the_bare_version() {
    assert_eq!(build_id("0.1.0", &Source::Packaged), "0.1.0");
}

#[test]
fn a_tree_with_no_readable_commit_says_the_commit_is_unknown() {
    assert_eq!(
        build_id("0.1.0", &Source::Unknown),
        "0.1.0 (commit unknown)"
    );
}

#[test]
fn a_commit_off_any_tag_prints_its_sha() {
    assert_eq!(at(&[]), "0.1.0 (abc1234)");
}

#[test]
fn the_release_tag_prints_the_bare_version() {
    assert_eq!(at(&["refs/tags/v0.1.0"]), "0.1.0");
}

// `git describe --exact-match` reports one tag and prefers an annotated
// one, so a lightweight release tag beside it was missed.
#[test]
fn the_release_tag_among_others_prints_the_bare_version() {
    assert_eq!(at(&["refs/tags/latest", "refs/tags/v0.1.0"]), "0.1.0");
}

// `cargo install --git <url> --tag v0.1.0` builds a checkout with no tags;
// cargo's own copy of the repository holds the tag, under this name.
#[test]
fn the_release_tag_in_cargos_copy_prints_the_bare_version() {
    assert_eq!(at(&["refs/remotes/origin/tags/v0.1.0"]), "0.1.0");
}

#[test]
fn a_tag_for_another_version_still_prints_the_sha() {
    assert_eq!(at(&["refs/tags/v0.0.9"]), "0.1.0 (abc1234)");
}

// The release tag matches whole, so a `starts_with` check fails here.
#[test]
fn a_pre_release_tag_still_prints_the_sha() {
    assert_eq!(at(&["refs/tags/v0.1.0-rc.1"]), "0.1.0 (abc1234)");
}

#[test]
fn a_branch_named_like_the_release_still_prints_the_sha() {
    assert_eq!(
        at(&[
            "refs/heads/v0.1.0",
            "refs/remotes/origin/v0.1.0",
            "refs/heads/tags/v0.1.0",
            "refs/remotes/origin/release/tags/v0.1.0",
        ]),
        "0.1.0 (abc1234)"
    );
}

#[test]
fn edits_to_the_release_commit_print_the_sha_marked_dirty() {
    assert_eq!(
        build_id(
            "0.1.0",
            &Source::Commit {
                sha: "abc1234",
                dirty: true,
                refs: &["refs/tags/v0.1.0"],
            }
        ),
        "0.1.0 (abc1234-dirty)"
    );
}

#[test]
fn the_refs_at_head_include_an_annotated_tag_through_its_peeled_line() {
    let head = "1111111111111111111111111111111111111111";
    let listing = format!(
        "{head}\tHEAD\n\
         2222222222222222222222222222222222222222\trefs/remotes/origin/tags/v0.1.0\n\
         {head}\trefs/remotes/origin/tags/v0.1.0^{{}}\n\
         {head}\trefs/tags/light\n\
         3333333333333333333333333333333333333333\trefs/tags/v0.0.9"
    );
    assert_eq!(
        refs_at(&listing, head),
        ["HEAD", "refs/remotes/origin/tags/v0.1.0", "refs/tags/light"]
    );
}

#[test]
fn the_ref_query_asks_for_the_release_tag_and_the_branch() {
    assert_eq!(
        ref_query("0.1.0", "refs/heads/main"),
        [
            "rev-parse",
            "--git-common-dir",
            "--git-path",
            "HEAD",
            "--git-path",
            "packed-refs",
            "--git-path",
            "reftable",
            "--git-path",
            "refs/heads",
            "--git-path",
            "refs/tags",
            "--git-path",
            "refs/tags/v0.1.0",
            "--git-path",
            "refs/heads/main",
        ]
    );
}

#[test]
fn a_detached_head_asks_for_no_branch() {
    let query = ref_query("0.1.0", "");
    assert_eq!(query.last().map(String::as_str), Some("refs/tags/v0.1.0"));
}

/// git's answer to [`ref_query`] for a repository at `../.git`, with HEAD on
/// `main` unless `detached`.
fn resolved(detached: bool) -> Vec<&'static str> {
    let mut lines = vec![
        "../.git",
        "../.git/HEAD",
        "../.git/packed-refs",
        "../.git/reftable",
        "../.git/refs/heads",
        "../.git/refs/tags",
        "../.git/refs/tags/v0.1.0",
    ];
    if !detached {
        lines.push("../.git/refs/heads/main");
    }
    lines
}

fn watches(resolved: &[&str], existing: &[&str]) -> Vec<String> {
    ref_watches(resolved, |path| existing.contains(&path)).expect("a full answer")
}

#[test]
fn the_loose_release_tag_and_branch_are_watched_as_their_own_files() {
    let existing = [
        "../.git/HEAD",
        "../.git/packed-refs",
        "../.git/refs/heads",
        "../.git/refs/tags",
        "../.git/refs/tags/v0.1.0",
        "../.git/refs/heads/main",
    ];
    assert_eq!(
        watches(&resolved(false), &existing),
        [
            "../.git/HEAD",
            "../.git/packed-refs",
            "../.git/refs/heads/main",
            "../.git/refs/tags/v0.1.0",
        ]
    );
}

// Before the release tag is made, and once `git gc` packs the branch, the
// file that changes has no path yet: its directory is what gets written.
#[test]
fn an_absent_tag_or_packed_branch_is_watched_through_its_directory() {
    let existing = [
        "../.git/HEAD",
        "../.git/packed-refs",
        "../.git/refs/heads",
        "../.git/refs/tags",
    ];
    assert_eq!(
        watches(&resolved(false), &existing),
        [
            "../.git/HEAD",
            "../.git/packed-refs",
            "../.git/refs/heads",
            "../.git/refs/tags",
        ]
    );
}

#[test]
fn a_detached_head_watches_no_branch() {
    let existing = ["../.git/HEAD", "../.git/refs/heads", "../.git/refs/tags"];
    assert_eq!(
        watches(&resolved(true), &existing),
        ["../.git/HEAD", "../.git/refs/tags"]
    );
}

// A reftable repository keeps its refs in `reftable/`, and a linked
// worktree's branches and tags are in the common directory's stack.
#[test]
fn a_reftable_repository_watches_both_stacks() {
    let mut answer = resolved(false);
    answer[0] = "../.git-common";
    answer[3] = "../.git/worktrees/wt/reftable";
    let existing = [
        "../.git/HEAD",
        "../.git/worktrees/wt/reftable",
        "../.git-common/reftable",
    ];
    assert_eq!(
        watches(&answer, &existing),
        [
            "../.git-common/reftable",
            "../.git/HEAD",
            "../.git/worktrees/wt/reftable",
        ]
    );
}

#[test]
fn a_short_answer_means_git_did_not_run() {
    assert_eq!(ref_watches(&[], |_| true), None);
    assert_eq!(ref_watches(&resolved(true)[..6], |_| true), None);
}

/// `--version` has to tell a build from `main` from the last release, or
/// "rebuild from `main` to get the fix" is advice a consumer can't verify.
/// git is the oracle, asked here and not through `build.rs`, so a build
/// script that stops consulting git, or misreads it, fails.
#[test]
fn version_is_bare_exactly_when_the_tree_is_the_clean_release() {
    let text = version_of(env!("CARGO_BIN_EXE_panschema"));
    let bare = concat!("panschema ", env!("CARGO_PKG_VERSION"));
    let id = text
        .strip_prefix(bare)
        .unwrap_or_else(|| panic!("`{text}` must start with `{bare}`"));

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if manifest_dir.join(".cargo_vcs_info.json").exists() {
        assert_eq!(id, "", "a packaged copy reports the bare version");
        return;
    }
    let workspace = manifest_dir
        .parent()
        .expect("the crate is a workspace member");
    let head = workspace
        .join(".git")
        .exists()
        .then(|| git_stdout(&["rev-parse", "HEAD"]))
        .flatten();
    let Some(head) = head else {
        assert_eq!(id, " (commit unknown)", "no commit to name here");
        return;
    };
    let mut status = vec!["status", "--porcelain", "--untracked-files=normal", "--"];
    status.extend(build_id::SOURCES);
    let dirty = git_stdout(&status).is_none_or(|changes| !changes.is_empty());
    // `--no-column`: with `column.ui=always`, git puts several tags on a
    // line even into a pipe.
    let on_release_tag =
        git_stdout(&["tag", "--no-column", "--points-at", "HEAD"]).is_some_and(|tags| {
            tags.lines()
                .any(|tag| tag == concat!("v", env!("CARGO_PKG_VERSION")))
        });
    if on_release_tag && !dirty {
        assert_eq!(id, "", "the clean release reports the bare version");
        return;
    }

    let sha = id
        .strip_prefix(" (")
        .and_then(|id| id.strip_suffix(')'))
        .and_then(|id| {
            if dirty {
                id.strip_suffix("-dirty")
            } else {
                Some(id)
            }
        })
        .unwrap_or_else(|| {
            panic!("a build that is not the clean release names its commit, -dirty={dirty}; got `{text}`")
        });
    // By prefix against the full sha: the length git abbreviates to grows
    // with the object count, so the short sha asked for now can be longer
    // than the one baked in at build time. Four is the shortest
    // `core.abbrev` allows.
    assert!(
        sha.len() >= 4 && head.starts_with(sha),
        "`{sha}` must abbreviate HEAD, {head}"
    );
}

#[test]
fn mdbook_panschema_prints_the_same_build_id_as_panschema() {
    let panschema = version_of(env!("CARGO_BIN_EXE_panschema"));
    assert_eq!(
        version_of(env!("CARGO_BIN_EXE_mdbook-panschema")),
        format!("mdbook-{panschema}"),
        "both binaries ship from one build and name it the same way"
    );
}

/// The trimmed `--version` line of the binary at `path`.
fn version_of(path: &str) -> String {
    let out = Command::new(path)
        .arg("--version")
        .output()
        .unwrap_or_else(|e| panic!("run {path}: {e}"));
    assert!(
        out.status.success(),
        "{path} --version failed; stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Trimmed stdout of git run in this crate's directory, `None` when it
/// fails. Only the variables that name a repository are cleared, as
/// `build.rs` clears them, so the two read git with the same
/// configuration.
fn git_stdout(args: &[&str]) -> Option<String> {
    let mut git = Command::new("git");
    git_location::clear_git_location(&mut git);
    let out = git
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(args)
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    Some(String::from_utf8(out.stdout).ok()?.trim().to_string())
}
