//! Running git in a repository the caller chose. Shared by the crate,
//! `build.rs`, and the integration tests, which include this file by
//! path, so each clears the same variables.

use std::process::Command;

/// The variables that tie git to one repository: the ones `git rev-parse
/// --local-env-vars` lists (and `GIT_INTERNAL_SUPER_PREFIX`, which git
/// before 2.40 listed), less `GIT_CONFIG_COUNT` and
/// `GIT_CONFIG_PARAMETERS`. Those two carry configuration, a credential or
/// a proxy among it, and git keeps them itself when it runs in a submodule.
pub(crate) const GIT_LOCATION_VARS: &[&str] = &[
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
];

/// Remove [`GIT_LOCATION_VARS`] from `command`'s environment, so git finds
/// its repository from the directory it runs in. A git hook exports
/// `GIT_DIR` (in a linked worktree, without `GIT_WORK_TREE`), and every
/// process started from the hook inherits it.
pub(crate) fn clear_git_location(command: &mut Command) {
    for var in GIT_LOCATION_VARS {
        command.env_remove(var);
    }
}
