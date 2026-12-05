//! Stages the wasm viz bundle (which `html_writer.rs` embeds from
//! `OUT_DIR` via `include_str!` / `include_bytes!`) from whichever
//! source this build has, so a fresh checkout compiles without a
//! manual `wasm-pack` step and a packaged crate compiles with no
//! workspace at all:
//!
//! 1. `viz-bundle/` inside the crate — present only in a published
//!    package, staged there by the release workflow's publish job.
//! 2. `../panschema-viz/pkg/` — the workspace bundle (CI's cached
//!    wasm-pack step, or a previous bootstrap).
//! 3. Neither present: bootstrap by running `wasm-pack` (workspace
//!    checkouts only; a packaged crate never reaches this arm).
//!
//! After the initial bundle exists, this script does nothing — it is
//! a one-time bootstrap, not a freshness tracker. Refreshing the
//! embedded bundle after a `panschema-viz` change is an explicit
//! step: run `scripts/dev-install.sh` (which rebuilds the bundle,
//! then `cargo install`s) for the dogfood loop, or `wasm-pack build`
//! by hand. Auto-detecting staleness here is deliberately avoided:
//! the bundle is produced by two paths (this script for fresh
//! checkouts, CI's explicit cached `wasm-pack` step), and any
//! freshness signal they'd have to share (mtime, hash) is fragile
//! across the CI cache boundary — an mtime check let a redundant
//! rebuild through on a cache-restored bundle and broke Windows CI.
//! CI's lint job stubs the pkg/ files with empty placeholders, which
//! satisfy `include_bytes!` for type-checking without needing
//! wasm-pack on the lint runner.
//!
//! It also stamps the build id `--version` prints; see
//! `emit_build_version`.

#[path = "build/build_id.rs"]
mod build_id;
#[path = "src/git_location.rs"]
mod git_location;

use build_id::Source;
use std::path::Path;
use std::process::{Command, Stdio};

const PKG_JS: &str = "../panschema-viz/pkg/panschema_viz.js";
const PKG_WASM: &str = "../panschema-viz/pkg/panschema_viz_bg.wasm";
const CRATE_JS: &str = "viz-bundle/panschema_viz.js";
const CRATE_WASM: &str = "viz-bundle/panschema_viz_bg.wasm";

fn main() {
    emit_build_version();

    if Path::new(CRATE_JS).exists() && Path::new(CRATE_WASM).exists() {
        stage_bundle(CRATE_JS, CRATE_WASM);
        return;
    }
    if Path::new(PKG_JS).exists() && Path::new(PKG_WASM).exists() {
        stage_bundle(PKG_JS, PKG_WASM);
        return;
    }

    if !wasm_pack_available() {
        eprintln!();
        eprintln!("error: `wasm-pack` is not on PATH. The HTML writer");
        eprintln!("       embeds the graph visualization bundle at");
        eprintln!("       compile time, so wasm-pack must be installed.");
        eprintln!();
        eprintln!("Fix: `cargo install wasm-pack`");
        eprintln!();
        std::process::exit(1);
    }

    // Debug builds get `--dev` (skips wasm-opt, ~15s/run); release
    // builds keep `--release` so shipped bundles stay size-optimized.
    let profile_flag = match std::env::var("PROFILE").as_deref() {
        Ok("release") => "--release",
        _ => "--dev",
    };

    // Use panschema-viz/target/ so wasm-pack's recursive cargo
    // doesn't fight the outer cargo for the workspace target lock.
    let status = Command::new("wasm-pack")
        .args(["build", "--target", "web", profile_flag])
        .current_dir("../panschema-viz")
        .env("CARGO_TARGET_DIR", "target")
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .expect("failed to spawn wasm-pack");

    if !status.success() {
        panic!("wasm-pack build failed (exit {status})");
    }
    stage_bundle(PKG_JS, PKG_WASM);
}

/// Copy the bundle into `OUT_DIR`, the one location `html_writer.rs`
/// embeds from — so the workspace layout and the packaged-crate layout
/// compile identically.
///
/// Only the staged pair is watched: cargo treats a missing
/// `rerun-if-changed` path as always stale, so watching the absent
/// layout would rerun this script and recompile the crate on every build.
fn stage_bundle(js: &str, wasm: &str) {
    println!("cargo:rerun-if-changed={js}");
    println!("cargo:rerun-if-changed={wasm}");
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR set by cargo");
    let out = Path::new(&out_dir);
    std::fs::copy(js, out.join("panschema_viz.js"))
        .unwrap_or_else(|e| panic!("stage {js} into OUT_DIR: {e}"));
    std::fs::copy(wasm, out.join("panschema_viz_bg.wasm"))
        .unwrap_or_else(|e| panic!("stage {wasm} into OUT_DIR: {e}"));
}

fn wasm_pack_available() -> bool {
    Command::new("wasm-pack")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Emit `PANSCHEMA_VERSION`: the crate version, plus the commit for builds
/// that aren't the release.
///
/// Without this, a binary built from `main` and a binary from the last
/// release both report the crate version, so `--version` can't tell a
/// consumer which code they have, and "build from `main` to get the fix" is
/// unverifiable advice. `build_id::build_id` decides the string; this reads
/// git for it.
fn emit_build_version() {
    let version = env!("CARGO_PKG_VERSION");

    // A packaged copy (crates.io, an unpacked tarball) carries cargo's
    // `.cargo_vcs_info.json`. Other than that, only this crate's own
    // checkout, whose root is the workspace above the member (`.git` is a
    // file in a worktree): git run from anywhere else would walk up to
    // whatever repository is around it, a home directory under git or a
    // project that vendors it, and report that one's HEAD.
    if Path::new(".cargo_vcs_info.json").exists() {
        emit_version(version, &Source::Packaged);
        return;
    }
    if !Path::new("../.git").exists() {
        emit_version(version, &Source::Unknown);
        return;
    }

    // Ahead of everything that can fail: a build that could not read git
    // has to run again once it can, to name its commit.
    watch_refs(version);
    for source in build_id::SOURCES
        .iter()
        .filter(|path| Path::new(path).exists())
    {
        println!("cargo:rerun-if-changed={source}");
    }

    let (Some(head), Some(sha)) = (
        git(&["rev-parse", "HEAD"]),
        git(&["rev-parse", "--short", "HEAD"]),
    ) else {
        println!(
            "cargo:warning=git could not read HEAD in this checkout; --version says the commit is unknown"
        );
        emit_version(version, &Source::Unknown);
        return;
    };

    // `--no-optional-locks`: a build must not take the index lock from a
    // git command the user is running. Untracked files count, so staging a
    // new one, which changes no watched path, does not change the answer.
    let mut status = vec![
        "--no-optional-locks",
        "status",
        "--porcelain",
        "--untracked-files=normal",
        "--",
    ];
    status.extend(build_id::SOURCES);
    let dirty = match git(&status) {
        Some(changes) => !changes.is_empty(),
        // Not knowing is not clean: a clean mark could pass for the release.
        None => {
            println!(
                "cargo:warning=git could not compare the sources with HEAD; --version marks the build -dirty"
            );
            true
        }
    };

    // `for-each-ref`, not `git tag`: with `column.ui=always`, `git tag`
    // prints several tags to a line even into a pipe.
    //
    // A failed query is not "no tags": on the release commit it would print
    // a sha. Keep the sha, which cannot pass for a release, and say so.
    let tags = git(&[
        "for-each-ref",
        "--points-at",
        "HEAD",
        "--format=%(refname)",
        "refs/tags",
    ])
    .unwrap_or_else(|| {
        println!("cargo:warning=git could not list the tags at HEAD; --version names the commit");
        String::new()
    });
    let origin = local_origin_refs();
    let refs: Vec<&str> = tags
        .lines()
        .chain(build_id::refs_at(&origin, &head))
        .collect();
    emit_version(
        version,
        &Source::Commit {
            sha: &sha,
            dirty,
            refs: &refs,
        },
    );
}

fn emit_version(version: &str, source: &Source) {
    println!(
        "cargo:rustc-env=PANSCHEMA_VERSION={}",
        build_id::build_id(version, source)
    );
}

/// The refs of `origin`, as `git ls-remote` lists them, in cargo's
/// checkout of a git dependency (marked by `.cargo-ok`). cargo clones it
/// from its own copy on this machine, which holds the tag it was asked for;
/// the checkout does not. Empty anywhere else, where `origin` may be a
/// network call away.
fn local_origin_refs() -> String {
    if !Path::new("../.cargo-ok").exists() {
        return String::new();
    }
    git(&["remote", "get-url", "origin"])
        .and_then(|url| git(&["ls-remote", &url]))
        .unwrap_or_default()
}

/// Re-run when the answer can have changed: a checkout (HEAD), a commit on
/// the checked-out branch, the release tag arriving or going, and a repack
/// (`packed-refs`, or `reftable` in a repo that uses that format). Which
/// paths stand for those is `build_id::ref_watches`'s decision.
fn watch_refs(version: &str) {
    // Empty on a detached HEAD, where a commit rewrites HEAD itself.
    let branch = git(&["symbolic-ref", "-q", "HEAD"]).unwrap_or_default();
    let query = build_id::ref_query(version, &branch);
    let query: Vec<&str> = query.iter().map(String::as_str).collect();
    let resolved = git(&query).unwrap_or_default();
    let resolved: Vec<&str> = resolved.lines().collect();
    match build_id::ref_watches(&resolved, |path| Path::new(path).exists()) {
        Some(paths) => {
            for path in paths {
                println!("cargo:rerun-if-changed={path}");
            }
        }
        // git cannot run here at all (not on PATH, or it refuses the
        // checkout), so the build says the commit is unknown, which cannot
        // pass for the release. Watching HEAD tries again at the next
        // checkout without recompiling the crate on every build.
        None => {
            let head = if Path::new("../.git/HEAD").exists() {
                "../.git/HEAD"
            } else {
                "../.git"
            };
            println!("cargo:rerun-if-changed={head}");
        }
    }
}

/// Trimmed stdout of a git command that succeeded, empty when it printed
/// nothing; `None` when it failed.
///
/// The variables that name a repository are cleared, so git reads this
/// checkout even when cargo runs from a git hook in another one, which
/// exports `GIT_DIR`.
fn git(args: &[&str]) -> Option<String> {
    let mut git = Command::new("git");
    git_location::clear_git_location(&mut git);
    let out = git
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8(out.stdout).ok()?.trim().to_string())
}
