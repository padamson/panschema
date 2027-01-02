//! The files `panschema migrate` writes: a schema's first migration, and
//! beside it the tables that migration makes.
//!
//! A later migration is the difference between the schema's tables and the
//! recorded ones, so they are saved while the schema still makes them.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::linkml::SchemaDefinition;
use crate::postgres_writer::render_migration_body;
use crate::relational::{Tables, tables};

/// The version every first migration carries. A runner rejects a migration
/// whose version is at or below the highest already applied, so emission is
/// append-only from here and never renumbers what came before.
const FIRST_MIGRATION_VERSION: u32 = 1;

/// No runner reads it: a runner takes only names of the form
/// [`migration_filename`] gives.
const STATE_FILE: &str = "panschema-state.json";

/// The state file's layout. A change an older panschema would misread
/// raises it.
const STATE_FORMAT: u32 = 1;

/// The tables a database has once every migration is applied.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct State {
    format: u32,
    /// The file's name and hash in one string, so that they share a line.
    /// Two branches that each add a migration then conflict when merged,
    /// even where they changed different tables.
    last_migration: String,
    #[serde(flatten)]
    tables: Tables,
}

impl State {
    fn new(migration: &str, sql: &[u8], tables: Tables) -> Self {
        Self {
            format: STATE_FORMAT,
            last_migration: fingerprint(migration, sql),
            tables,
        }
    }

    fn to_json(&self) -> String {
        let mut json = serde_json::to_string_pretty(self).expect("a state is plain data");
        json.push('\n');
        json
    }
}

fn fingerprint(migration: &str, sql: &[u8]) -> String {
    format!("{migration} sha256:{}", hex::encode(Sha256::digest(sql)))
}

/// What a run wrote.
#[derive(Debug, PartialEq)]
pub enum Written {
    MigrationAndState {
        migration: PathBuf,
        state: PathBuf,
    },
    /// The migration was there with no record of its tables.
    State {
        migration: PathBuf,
        state: PathBuf,
    },
    Nothing {
        migration: PathBuf,
    },
}

/// Why a run stopped. Each but [`MigrateError::Io`] means nothing was
/// written.
#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    #[error(
        "{} has CRLF line endings, and panschema wrote it with LF. A runner compares a \
         migration's bytes, so add `*.sql text eol=lf` to .gitattributes and check the file out \
         again.",
        migration.display()
    )]
    LineEndings { migration: PathBuf },

    #[error(
        "{} is not empty: it already contains {}. panschema only writes the first migration \
         into an empty directory; emitting an incremental migration against existing history is \
         not supported yet.",
        dir.display(),
        found.join(", ")
    )]
    OtherMigrations { dir: PathBuf, found: Vec<String> },

    #[error(
        "{} is not the first migration this schema makes, so the tables it makes cannot be \
         recorded. If no database has it yet, delete it and run this command again. Otherwise, \
         if the file was edited, restore it; if the schema has changed, run this command on the \
         schema as it was; if another panschema wrote it, panschema 0.8.0 can record what 0.7 \
         wrote, and may not be able to record what an earlier release did.",
        migration.display()
    )]
    UnknownTables { migration: PathBuf },

    #[error(
        "{} makes the tables this schema made before panschema 0.8.0, which ignored a \
         `required: false` or `multivalued: false` in a class's `slot_usage`. To record them, \
         take those statements out of the schema, run this command, and put them back.",
        migration.display()
    )]
    FalseWasIgnored { migration: PathBuf },

    #[error(
        "the schema's tables have changed since {} was written. If no database has it yet, \
         delete it and {STATE_FILE} and run this command again. Writing the migration that \
         changes an existing database is not supported yet.",
        migration.display()
    )]
    TablesChanged { migration: PathBuf },

    #[error(
        "{} does not record the migration beside it: it names `{recorded}`, and the directory \
         holds {found}. If no database has the migration yet, delete both files and run this \
         command again. Otherwise restore the one that changed.",
        state.display()
    )]
    StateDisagrees {
        state: PathBuf,
        recorded: String,
        found: String,
    },

    #[error(
        "{} records other tables than {} makes. Delete the state file and run this command \
         again to record them.",
        state.display(),
        migration.display()
    )]
    StateEdited { state: PathBuf, migration: PathBuf },

    #[error(
        "{} has format {found}, and this panschema reads format {STATE_FORMAT}. Use the \
         panschema release that wrote it, or a later one.",
        state.display()
    )]
    UnknownFormat { state: PathBuf, found: u32 },

    #[error(
        "{} cannot be read as a state file: {error}. Resolve its merge conflict if it has one, \
         or restore it from version control.",
        state.display()
    )]
    UnreadableState {
        state: PathBuf,
        error: serde_json::Error,
    },

    #[error("{}: {error}", path.display())]
    Io {
        path: PathBuf,
        error: std::io::Error,
    },
}

/// Write `schema`'s first migration and its state file into `dir`, or the
/// state file alone where the migration is already there without one.
///
/// A migration is never rewritten. An I/O error can leave it without its
/// state file, which the next run adds.
pub fn write_first_migration(
    schema: &SchemaDefinition,
    dir: &Path,
) -> Result<Written, MigrateError> {
    let filename = migration_filename(&schema.name, FIRST_MIGRATION_VERSION);
    let sql = render_migration_body(schema);
    let tables = tables(schema);
    let migration = dir.join(&filename);
    let state = dir.join(STATE_FILE);

    let found = migrations_in(dir)?;
    let recorded = read_state(&state)?;
    let on_disk = match found.as_slice() {
        [] => None,
        [only] if *only == filename => Some(std::fs::read(&migration).map_err(at(&migration))?),
        _ => {
            return Err(MigrateError::OtherMigrations {
                dir: dir.to_path_buf(),
                found,
            });
        }
    };
    let Some(on_disk) = on_disk else {
        if let Some(recorded) = recorded {
            return Err(MigrateError::StateDisagrees {
                state,
                recorded: recorded.last_migration,
                found: "no migration".to_string(),
            });
        }
        std::fs::create_dir_all(dir).map_err(at(dir))?;
        write(&migration, &sql)?;
        write(
            &state,
            &State::new(&filename, sql.as_bytes(), tables).to_json(),
        )?;
        return Ok(Written::MigrationAndState { migration, state });
    };

    let as_written = |bytes: &[u8]| match &recorded {
        Some(recorded) => recorded.last_migration == fingerprint(&filename, bytes),
        None => bytes == sql.as_bytes(),
    };
    if !as_written(&on_disk) {
        let with_lf = String::from_utf8_lossy(&on_disk).replace("\r\n", "\n");
        if as_written(with_lf.as_bytes()) {
            return Err(MigrateError::LineEndings { migration });
        }
        return Err(match recorded {
            Some(recorded) => MigrateError::StateDisagrees {
                state,
                recorded: recorded.last_migration,
                found: format!("`{}`", fingerprint(&filename, &on_disk)),
            },
            None if on_disk == render_migration_body(&without_stated_false(schema)).as_bytes() => {
                MigrateError::FalseWasIgnored { migration }
            }
            None => MigrateError::UnknownTables { migration },
        });
    }

    match recorded {
        None => {
            write(&state, &State::new(&filename, &on_disk, tables).to_json())?;
            Ok(Written::State { migration, state })
        }
        Some(recorded) if recorded.tables == tables => Ok(Written::Nothing { migration }),
        // The migration is the one these tables make, so the record is wrong.
        Some(_) if on_disk == sql.as_bytes() => Err(MigrateError::StateEdited { state, migration }),
        Some(_) => Err(MigrateError::TablesChanged { migration }),
    }
}

/// Migration filenames already in `dir`, sorted. A missing directory reads
/// as empty — that is the ordinary first run, not an error.
fn migrations_in(dir: &Path) -> Result<Vec<String>, MigrateError> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(at(dir))? {
        let name = entry.map_err(at(dir))?.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".sql") {
            names.push(name.into_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// The state file, or `None` where there is none yet.
fn read_state(path: &Path) -> Result<Option<State>, MigrateError> {
    #[derive(Deserialize)]
    struct Format {
        format: u32,
    }

    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(at(path)(error)),
    };
    let unreadable = |error| MigrateError::UnreadableState {
        state: path.to_path_buf(),
        error,
    };
    // Read alone first: another format may hold anything else.
    let Format { format } = serde_json::from_str(&text).map_err(unreadable)?;
    if format != STATE_FORMAT {
        return Err(MigrateError::UnknownFormat {
            state: path.to_path_buf(),
            found: format,
        });
    }
    serde_json::from_str(&text).map(Some).map_err(unreadable)
}

/// `schema` as panschema read it before 0.8.0, when a `false` stated in
/// `slot_usage` was the same as saying nothing.
fn without_stated_false(schema: &SchemaDefinition) -> SchemaDefinition {
    let mut schema = schema.clone();
    for class in schema.classes.values_mut() {
        for slot in class.slot_usage.values_mut() {
            slot.required = slot.required.filter(|required| *required);
            slot.multivalued = slot.multivalued.filter(|multivalued| *multivalued);
        }
    }
    schema
}

/// Write a whole file or none of it, so that a run cut short leaves nothing
/// the next one would take for an edited file.
fn write(path: &Path, text: &str) -> Result<(), MigrateError> {
    let partial = partial(path);
    std::fs::write(&partial, text).map_err(at(&partial))?;
    std::fs::rename(&partial, path).map_err(at(path))
}

fn at(path: &Path) -> impl FnOnce(std::io::Error) -> MigrateError {
    let path = path.to_path_buf();
    move |error| MigrateError::Io { path, error }
}

/// The filename a versioned runner discovers: `V<version>__<name>.sql`.
///
/// The name half must be word characters only — a runner's discovery
/// pattern is `^([U|V])(\d+(?:\.\d+)?)__(\w+)`, and a file it cannot parse
/// is skipped in silence rather than reported. Snake-casing the schema name
/// keeps it inside that set.
fn migration_filename(schema_name: &str, version: u32) -> String {
    format!("V{version}__{}.sql", crate::casing::snake_case(schema_name))
}

fn partial(path: &Path) -> PathBuf {
    path.with_extension("partial")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const V1: &str = "V1__depot.sql";

    /// A depot with these `classes`, whose slots `id`, `label` (required),
    /// and `marks` (a list) they share.
    fn depot(classes: &str) -> SchemaDefinition {
        serde_norway::from_str(&format!(
            "id: https://example.org/depot\nname: depot\ndefault_range: string\n\
             slots:\n  id: {{identifier: true}}\n  label: {{required: true}}\n  \
             marks: {{multivalued: true}}\nclasses:\n{classes}"
        ))
        .expect("schema")
    }

    fn crates() -> SchemaDefinition {
        depot("  Crate: {slots: [id, label, marks]}\n")
    }

    fn crates_and_bays() -> SchemaDefinition {
        depot("  Bay: {slots: [id]}\n  Crate: {slots: [id, label, marks]}\n")
    }

    fn files(dir: &Path) -> BTreeMap<String, String> {
        std::fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| {
                let entry = entry.expect("entry");
                (
                    entry.file_name().into_string().expect("utf-8 name"),
                    std::fs::read_to_string(entry.path()).expect("read file"),
                )
            })
            .collect()
    }

    /// A directory `migrate` has just filled for `schema`.
    fn migrated(schema: &SchemaDefinition) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        write_first_migration(schema, dir.path()).expect("first run");
        dir
    }

    /// Run on a directory that has to be refused, and return why, having
    /// checked that its files are as they were.
    fn refusal(schema: &SchemaDefinition, dir: &Path) -> MigrateError {
        let before = files(dir);
        let result = write_first_migration(schema, dir);
        assert_eq!(files(dir), before, "a refused run changed the directory");
        result.expect_err("the run should be refused")
    }

    #[test]
    fn each_run_reports_what_it_wrote() {
        let parent = tempfile::tempdir().expect("tempdir");
        let dir = parent.path().join("db/migrations");
        let (migration, state) = (dir.join(V1), dir.join(STATE_FILE));
        let run = || write_first_migration(&crates(), &dir).expect("run");

        assert_eq!(
            run(),
            Written::MigrationAndState {
                migration: migration.clone(),
                state: state.clone()
            },
            "a missing directory gets both files"
        );
        assert_eq!(
            run(),
            Written::Nothing {
                migration: migration.clone()
            },
            "a second run has nothing to add"
        );
        std::fs::remove_file(&state).expect("remove state");
        assert_eq!(
            run(),
            Written::State { migration, state },
            "a migration with no state file gains one"
        );
    }

    /// The file is read back by every later panschema, so its layout is a
    /// contract: a change here needs a new `STATE_FORMAT` or a reader that
    /// takes both.
    #[test]
    fn the_state_file_records_every_part_of_the_tables() {
        let schema = depot(
            "  Crate:\n    slots: [id, label, marks]\n    \
             attributes:\n      state: {range: State, required: true}\n      \
             weight: {range: integer, minimum_value: 1}\n      bay: {range: Bay}\n    \
             unique_keys:\n      spot: {unique_key_slots: [label, bay]}\n    \
             rules:\n      - preconditions: {slot_conditions: {state: {equals_string: full}}}\n        \
             postconditions: {slot_conditions: {weight: {required: true}}}\n  \
             Bay:\n    attributes:\n      code: {key: true}\n      \
             crates: {range: Crate, multivalued: true}\n\
             enums:\n  State: {permissible_values: {full: {}, empty: {}}}\n",
        );
        let dir = migrated(&schema);
        let written = files(dir.path());
        let hash = hex::encode(Sha256::digest(&written[V1]));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &written[STATE_FILE].replace(&hash, "<hash>")
            )
            .expect("JSON"),
            serde_json::from_str::<serde_json::Value>(include_str!(
                "../tests/fixtures/migrate_state.json"
            ))
            .expect("JSON"),
        );
        let read: State = serde_json::from_str(&written[STATE_FILE]).expect("read back");
        assert_eq!(
            read,
            State::new(V1, written[V1].as_bytes(), tables(&schema)),
            "reading the file gives the value that was written"
        );
    }

    #[test]
    fn a_directory_of_other_migrations_is_refused() {
        for (also, found) in [
            ("V2__depot.sql", vec![V1, "V2__depot.sql"]),
            ("V1__crates.sql", vec!["V1__crates.sql", V1]),
        ] {
            let dir = migrated(&crates());
            std::fs::write(dir.path().join(also), "SELECT 1;\n").expect("write");
            let why = refusal(&crates(), dir.path());
            assert!(
                matches!(&why, MigrateError::OtherMigrations { found: f, .. } if *f == found),
                "{why:?}"
            );
        }
    }

    #[test]
    fn a_lone_migration_of_another_name_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("V1__by_hand.sql"), "SELECT 1;\n").expect("write");
        let why = refusal(&crates(), dir.path());
        assert!(
            matches!(&why, MigrateError::OtherMigrations { found, .. } if *found == ["V1__by_hand.sql"]),
            "{why:?}"
        );
    }

    #[test]
    fn a_file_that_is_no_migration_does_not_count_as_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(".gitkeep"), "").expect("write");
        assert!(matches!(
            write_first_migration(&crates(), dir.path()),
            Ok(Written::MigrationAndState { .. })
        ));
    }

    #[test]
    fn a_migration_with_no_state_file_is_refused_when_the_schema_makes_another() {
        let dir = migrated(&crates());
        std::fs::remove_file(dir.path().join(STATE_FILE)).expect("remove state");
        let why = refusal(&crates_and_bays(), dir.path());
        assert!(matches!(why, MigrateError::UnknownTables { .. }), "{why:?}");
    }

    /// The migration is the one the schema makes with its `false`s taken
    /// out, which is what panschema 0.7 wrote for it with them in.
    #[test]
    fn a_migration_written_when_a_stated_false_was_ignored_says_how_to_record_it() {
        let relaxed = |usage: &str| {
            depot(&format!(
                "  Crate:\n    slots: [id, label, marks]\n    slot_usage: {usage}\n"
            ))
        };
        let strict = relaxed("{label: {}, marks: {}}");
        for usage in [
            "{label: {required: false}}",
            "{marks: {multivalued: false}}",
        ] {
            let schema = relaxed(usage);
            let dir = migrated(&strict);
            std::fs::remove_file(dir.path().join(STATE_FILE)).expect("remove state");

            let why = refusal(&schema, dir.path());
            assert!(
                matches!(why, MigrateError::FalseWasIgnored { .. }),
                "{usage}: {why:?}"
            );

            let recorded = write_first_migration(&strict, dir.path());
            assert!(
                matches!(recorded, Ok(Written::State { .. })),
                "{usage}: following the message records the tables; got {recorded:?}"
            );
            let why = refusal(&schema, dir.path());
            assert!(
                matches!(why, MigrateError::TablesChanged { .. }),
                "{usage}: with the statement back, the change is waiting; got {why:?}"
            );
        }
    }

    #[test]
    fn a_schema_whose_tables_changed_since_they_were_recorded_is_refused() {
        let dir = migrated(&crates());
        let why = refusal(&crates_and_bays(), dir.path());
        assert!(matches!(why, MigrateError::TablesChanged { .. }), "{why:?}");
    }

    /// The tables decide whether the schema changed, not the SQL's spelling,
    /// which a later panschema may print another way.
    #[test]
    fn a_migration_spelled_another_way_still_records_the_same_tables() {
        let dir = migrated(&crates());
        let sql = "-- the same tables, as another release prints them\n";
        std::fs::write(dir.path().join(V1), sql).expect("write");
        let state = State::new(V1, sql.as_bytes(), tables(&crates()));
        std::fs::write(dir.path().join(STATE_FILE), state.to_json()).expect("write");
        assert!(matches!(
            write_first_migration(&crates(), dir.path()),
            Ok(Written::Nothing { .. })
        ));
    }

    #[test]
    fn a_state_file_that_does_not_match_its_migration_is_refused() {
        let edited = migrated(&crates());
        std::fs::write(edited.path().join(V1), "SELECT 1;\n").expect("write");
        let why = refusal(&crates(), edited.path());
        assert!(
            matches!(&why, MigrateError::StateDisagrees { found, .. }
                if *found == format!("`{}`", fingerprint(V1, b"SELECT 1;\n"))),
            "an edited migration: {why:?}"
        );

        let missing = migrated(&crates());
        std::fs::remove_file(missing.path().join(V1)).expect("remove migration");
        let why = refusal(&crates(), missing.path());
        assert!(
            matches!(&why, MigrateError::StateDisagrees { found, .. } if found == "no migration"),
            "a deleted migration: {why:?}"
        );
    }

    /// Git can check a file out with CRLF line endings. A runner compares
    /// bytes, so the migration is refused, with the cause named.
    #[test]
    fn a_migration_checked_out_with_other_line_endings_is_refused_as_that() {
        let dir = migrated(&crates());
        let crlf = files(dir.path())[V1].replace('\n', "\r\n");
        std::fs::write(dir.path().join(V1), crlf).expect("write");
        let why = refusal(&crates(), dir.path());
        assert!(matches!(why, MigrateError::LineEndings { .. }), "{why:?}");
        let why = refusal(&crates_and_bays(), dir.path());
        assert!(
            matches!(why, MigrateError::LineEndings { .. }),
            "the recorded hash is enough to tell: {why:?}"
        );

        std::fs::remove_file(dir.path().join(STATE_FILE)).expect("remove state");
        let why = refusal(&crates(), dir.path());
        assert!(
            matches!(why, MigrateError::LineEndings { .. }),
            "with no state file: {why:?}"
        );
    }

    #[test]
    fn a_run_that_fails_between_the_two_files_is_completed_by_the_next() {
        let dir = tempfile::tempdir().expect("tempdir");
        let blocker = partial(&dir.path().join(STATE_FILE));
        std::fs::create_dir(&blocker).expect("block the state file's write");
        let why = write_first_migration(&crates(), dir.path()).expect_err("the write fails");
        assert!(
            matches!(&why, MigrateError::Io { path, .. } if *path == blocker),
            "{why:?}"
        );
        assert!(!dir.path().join(STATE_FILE).exists());

        std::fs::remove_dir(&blocker).expect("unblock");
        assert!(matches!(
            write_first_migration(&crates(), dir.path()),
            Ok(Written::State { .. })
        ));
        assert_eq!(files(dir.path()), files(migrated(&crates()).path()));
    }

    #[test]
    fn a_state_file_with_other_tables_than_its_migration_is_refused() {
        let dir = migrated(&crates());
        let sql = &files(dir.path())[V1];
        let state = State::new(V1, sql.as_bytes(), tables(&crates_and_bays()));
        std::fs::write(dir.path().join(STATE_FILE), state.to_json()).expect("write");
        let why = refusal(&crates(), dir.path());
        assert!(matches!(why, MigrateError::StateEdited { .. }), "{why:?}");

        std::fs::remove_file(dir.path().join(STATE_FILE)).expect("remove state");
        assert!(
            matches!(
                write_first_migration(&crates(), dir.path()),
                Ok(Written::State { .. })
            ),
            "following the message records the migration's own tables"
        );
    }

    #[test]
    fn a_state_file_this_panschema_cannot_read_is_refused() {
        let dir = migrated(&crates());
        let state = dir.path().join(STATE_FILE);

        // A later format may hold anything else, so only `format` is read.
        std::fs::write(&state, r#"{"format": 2, "last_migration": ["new"]}"#).expect("write");
        let why = refusal(&crates(), dir.path());
        assert!(
            matches!(why, MigrateError::UnknownFormat { found: 2, .. }),
            "{why:?}"
        );

        for text in ["<<<<<<< HEAD\n{}\n", r#"{"format": 1}"#] {
            std::fs::write(&state, text).expect("write");
            let why = refusal(&crates(), dir.path());
            assert!(
                matches!(why, MigrateError::UnreadableState { .. }),
                "{text}: {why:?}"
            );
        }
    }

    #[test]
    fn a_state_file_that_cannot_be_opened_is_not_taken_for_a_missing_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join(STATE_FILE);
        std::fs::create_dir(&state).expect("a directory in the file's place");
        let why = write_first_migration(&crates(), dir.path()).expect_err("unreadable");
        assert!(
            matches!(&why, MigrateError::Io { path, .. } if *path == state),
            "{why:?}"
        );
        assert!(!dir.path().join(V1).exists(), "nothing was written");
    }

    /// Whether `git` merges two versions of a state file without a conflict.
    fn merges(base: &State, ours: &State, theirs: &State) -> bool {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = [("ours", ours), ("base", base), ("theirs", theirs)].map(|(name, state)| {
            let path = dir.path().join(name);
            std::fs::write(&path, state.to_json()).expect("write");
            path
        });
        let out = std::process::Command::new("git")
            .args(["merge-file", "-p"])
            .args(&paths)
            .output()
            .expect("run git merge-file");
        let status = out.status.code().expect("git exited");
        assert!(
            status < 128,
            "git could not merge: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        status == 0
    }

    #[test]
    fn two_branches_that_each_add_a_migration_conflict_in_the_state_file() {
        let class = |name: &str| format!("  {name}: {{slots: [id, label, marks]}}\n");
        let schema =
            |names: &[&str]| tables(&depot(&names.iter().map(|n| class(n)).collect::<String>()));
        let (base, ours, theirs) = (
            || schema(&["Crate", "Pallet"]),
            || schema(&["Bay", "Crate", "Pallet"]),
            || schema(&["Crate", "Pallet", "Van"]),
        );
        let first = State::new(V1, b"1", base());

        assert!(
            merges(
                &first,
                &State::new(V1, b"1", ours()),
                &State::new(V1, b"1", theirs())
            ),
            "the tables alone merge, so the migration's line is what conflicts below"
        );
        assert!(!merges(
            &first,
            &State::new("V2__bay.sql", b"2", ours()),
            &State::new("V2__van.sql", b"3", theirs())
        ));
    }
}
