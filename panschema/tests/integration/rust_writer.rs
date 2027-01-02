//! End-to-end integration tests for the Rust codegen writer.
//!
//! The default-run backstop is the checked-in `tests/fixtures/codegen.yaml`
//! schema: it exercises every codegen construct and is rendered, parsed,
//! and compiled in a scratch crate with no network access. Any codegen
//! branch that regresses fails this test at `cargo build` time rather
//! than slipping through a text assertion.
//!
//! The `scimantic_*` tests provide real-world dogfood against the
//! scimantic-schema v0.1.0 LinkML schema. The schema is a frozen vendored
//! snapshot checked in at `tests/fixtures/dogfood/scimantic-schema/v0.1.0.yaml`,
//! so these tests also run by default with no network access. Broader
//! render/compile coverage across every vendored dogfood release lives in
//! the sibling `dogfood` module (`tests/integration/dogfood.rs`).

use std::path::{Path, PathBuf};
use std::process::Command;

use panschema::io::Reader;
use panschema::linkml::SchemaDefinition;
use panschema::rust_writer::RustWriter;
use panschema::yaml_reader::YamlReader;

/// Read the checked-in self-contained codegen fixture through the same
/// reader path the CLI uses. No network: the schema lives in-tree at
/// `tests/fixtures/codegen.yaml` and has no `imports` or external refs.
fn read_codegen_fixture() -> SchemaDefinition {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("codegen.yaml");
    YamlReader::new()
        .read(&path)
        .expect("parse local codegen fixture")
}

/// Read the frozen vendored scimantic-schema v0.1.0 snapshot through the
/// same reader path the CLI uses. No network: the schema lives in-tree at
/// `tests/fixtures/dogfood/scimantic-schema/v0.1.0.yaml`.
fn read_scimantic() -> SchemaDefinition {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("dogfood")
        .join("scimantic-schema")
        .join("v0.1.0.yaml");
    YamlReader::new()
        .read(&path)
        .expect("parse vendored scimantic schema")
}

/// Extract the body of `pub struct <name> { ... }` from a render output.
fn extract_struct<'a>(body: &'a str, name: &str) -> &'a str {
    let needle = format!("pub struct {name} {{");
    let start = body
        .find(&needle)
        .unwrap_or_else(|| panic!("`pub struct {name}` not found in render"));
    let after = &body[start + needle.len()..];
    let end = after
        .find("\n}")
        .unwrap_or_else(|| panic!("unterminated `pub struct {name}` block"));
    &after[..end]
}

// ---------------------------------------------------------------------------
// Local-fixture compile backstop (default run, no network)
// ---------------------------------------------------------------------------

/// The self-contained `codegen.yaml` fixture renders to Rust that parses,
/// compiles in a downstream crate, and behaves correctly under a serde
/// JSON round-trip. This is the compiled backstop for the writer: every
/// codegen construct in the fixture is exercised by `cargo build`, so a
/// regression in any of them (keyword escaping, `ifabsent` defaults,
/// `Box` recursion, `any_of` unions, derive selection, …) fails here
/// rather than slipping past a text assertion.
///
/// The consumer source (`CODEGEN_CONSUMER`) constructs instances using
/// the keyword-escaped fields (`r#type`, `r#move`) and the
/// `ifabsent`-defaulted field (`status`), then round-trips through JSON:
/// an absent `status` must deserialize to its `ItemStatus::planned`
/// default, and the keyword permissible value `virtual` must serialize
/// back to its original wire name `"virtual"`.
#[test]
fn codegen_fixture_compiles_and_round_trips_in_downstream_crate() {
    let schema = read_codegen_fixture();
    let body = RustWriter::new().render(&schema);
    assert!(
        body.contains("serde_json = \"1\""),
        "designated enums put serde_json in the header's requirements"
    );

    syn::parse_file(&body).unwrap_or_else(|e| {
        let preview = body.chars().take(2000).collect::<String>();
        panic!("generated Rust failed to parse: {e}\n--- preview (first 2k chars) ---\n{preview}")
    });

    // The jiff module rides in the same scratch crate — one dependency
    // resolve and one build proves both time-crate mappings, including
    // the wire contract: temporal fields serialize as RFC 3339 /
    // ISO 8601 strings (trailing-Z timestamps) under either crate, so
    // switching crates never moves the wire format.
    let jiff_body = RustWriter::with_time_crate(panschema::rust_writer::TimeCrate::Jiff)
        .render(&temporal_schema());

    let tmp = tempfile::tempdir().expect("tempdir for codegen scratch crate");
    write_codegen_scratch_crate(tmp.path(), &body, &jiff_body);
    cargo_run_scratch(tmp.path());
}

/// A minimal schema covering all three temporal ranges, for the jiff
/// module compiled alongside the chrono fixture module.
fn temporal_schema() -> SchemaDefinition {
    use panschema::linkml::{ClassDefinition, SlotDefinition};
    let mut schema = SchemaDefinition::new("temporal");
    let mut event = ClassDefinition::new("Event");
    for (slot_name, range) in [("id", "string"), ("at", "datetime"), ("day", "date")] {
        let mut slot = SlotDefinition::new(slot_name);
        slot.range = Some(range.to_string());
        slot.required = Some(true);
        if slot_name == "id" {
            slot.identifier = true;
        }
        event.attributes.insert(slot_name.to_string(), slot);
    }
    schema.classes.insert("Event".to_string(), event);
    schema
}

/// The codegen fixture renders deliberately non-canonical layout, so
/// `rustfmt --check` passing proves the in-file skip pragma — not luck —
/// keeps generated code stable. rustfmt is a standing requirement of this
/// repo (the commit gate runs it), so its absence is a failure, not a skip.
#[test]
fn rustfmt_leaves_generated_code_untouched() {
    let rustfmt = rustfmt_bin();
    let body = RustWriter::new().render(&read_codegen_fixture());
    assert!(
        body.contains("#![cfg_attr(rustfmt, rustfmt_skip)]"),
        "render must emit the file-level rustfmt skip for this check to mean anything"
    );

    let tmp = tempfile::tempdir().expect("tempdir for rustfmt check");
    let file = tmp.path().join("generated.rs");
    std::fs::write(&file, &body).expect("write generated file");

    let status = Command::new(&rustfmt)
        .args(["--edition", "2021", "--check"])
        .arg(&file)
        .status()
        .expect("invoke rustfmt --check");
    assert!(
        status.success(),
        "rustfmt --check must report no changes for skip-pragma'd generated code (exit {:?})",
        status.code()
    );
}

/// Locate `rustfmt` via `rustup which`, falling back to `PATH`. rustfmt is a
/// standing requirement of this repo (the commit gate runs it), so a host
/// without it fails here rather than skipping whatever asked for it.
fn rustfmt_bin() -> PathBuf {
    if let Ok(out) = Command::new("rustup").args(["which", "rustfmt"]).output()
        && out.status.success()
    {
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    Command::new("rustfmt")
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|_| PathBuf::from("rustfmt"))
        .expect("rustfmt on this host: `rustup component add rustfmt`")
}

// ---------------------------------------------------------------------------
// Acceptance tests
// ---------------------------------------------------------------------------

/// The full scimantic schema renders to syntactically valid Rust source.
#[test]
fn scimantic_renders_as_syntactically_valid_rust() {
    let schema = read_scimantic();
    let body = RustWriter::new().render(&schema);
    syn::parse_file(&body).unwrap_or_else(|e| {
        let preview = body.chars().take(2000).collect::<String>();
        panic!("generated Rust failed to parse: {e}\n--- preview (first 2k chars) ---\n{preview}")
    });
}

/// A class declared with `is_a: Parent` produces a `pub trait Parent`
/// with supertrait bounds following the LinkML inheritance chain, plus
/// an `impl Parent for Child` block for every concrete descendant.
/// Verified against the `UncertaintyModel → Vagueness` chain because
/// `UncertaintyModel` has non-empty direct slots, exercising both the
/// trait emission and the inheritance-flattening path.
#[test]
fn scimantic_classes_with_is_a_get_trait_impls() {
    let schema = read_scimantic();
    let body = RustWriter::new().render(&schema);
    assert!(
        body.contains("pub trait UncertaintyModel"),
        "expected `pub trait UncertaintyModel`; not found in render"
    );
    assert!(
        body.contains("impl UncertaintyModel for Vagueness"),
        "expected `impl UncertaintyModel for Vagueness`; not found in render"
    );
}

/// `slot_usage` on a subclass refines the inherited slot's range,
/// `required`, and `multivalued`. The generated subclass struct uses the
/// refined definition. `Question.wasGeneratedBy` has its range narrowed
/// from the parent slot's `Activity` to `QuestionFormation`, and the
/// generated field reflects the refinement.
///
/// `QuestionFormation` is a leaf struct (no subclasses) so class-typed
/// single-valued fields are wrapped in `Box` to keep struct layouts
/// finite when classes transitively reference themselves.
#[test]
fn scimantic_slot_usage_overrides_apply_to_subclass_fields() {
    let schema = read_scimantic();
    let body = RustWriter::new().render(&schema);
    let question = extract_struct(&body, "Question");
    assert!(
        question.contains("pub was_generated_by: Option<Box<QuestionFormation>>")
            || question.contains("pub was_generated_by: Box<QuestionFormation>"),
        "expected `Question.was_generated_by` to use the refined range `QuestionFormation`; \
         got struct body:\n{question}"
    );
}

/// A slot whose range is declared via `any_of: [A, B, C]` produces a
/// per-slot union enum with `#[serde(untagged)]` and one variant per
/// member type. scimantic uses this on `Question.wasDerivedFrom`
/// (any of `Question | Annotation | Evidence`), among others.
#[test]
fn scimantic_any_of_ranges_become_untagged_enums() {
    let schema = read_scimantic();
    let body = RustWriter::new().render(&schema);
    assert!(
        body.contains("#[serde(untagged)]"),
        "expected at least one `#[serde(untagged)]` enum (any_of union); not found in render"
    );
}

/// The generated module compiles in a downstream consumer crate that
/// depends on `serde` + `chrono`, and the generated public API is
/// usable: a `Question` is constructible via struct literal with the
/// expected fields. Catches three failure modes that `syn::parse_file`
/// cannot see:
///
/// 1. Undefined type references and missing imports in the generated
///    code (caught at `cargo build` time).
/// 2. Derive bounds that the generated types don't satisfy (e.g. a
///    field whose type isn't `Clone` when `#[derive(Clone)]` is asked).
/// 3. Field-shape regressions on the public-facing struct API
///    (extra/missing/renamed fields would fail the struct-literal
///    construction).
#[test]
fn scimantic_question_can_be_constructed_in_downstream_crate() {
    let schema = read_scimantic();
    let body = RustWriter::new().render(&schema);

    let tmp = tempfile::tempdir().expect("tempdir for scratch crate");
    write_scratch_crate(tmp.path(), &body);
    cargo_build_scratch(tmp.path());
}

/// Re-running the writer over the same schema produces byte-identical
/// output. Idempotency falls out for free from sorted `BTreeMap`
/// iteration in `render()`, but it's worth asserting against a real
/// schema in case a `HashMap` ever sneaks into the writer or the IR.
#[test]
fn scimantic_renders_idempotently() {
    let schema = read_scimantic();
    let writer = RustWriter::new();
    let first = writer.render(&schema);
    let second = writer.render(&schema);
    assert_eq!(
        first, second,
        "writer output should be deterministic across runs"
    );
}

/// Invoke `cargo build --quiet` on a scratch crate rooted at `root`.
///
/// `CARGO_TARGET_DIR` is overridden so the scratch crate's build
/// artifacts land inside `CARGO_TARGET_TMPDIR` rather than polluting the
/// workspace target dir. `CARGO_HOME` is inherited so registry downloads
/// (serde, chrono) are cached across runs.
fn cargo_build_scratch(root: &Path) {
    let status = Command::new("cargo")
        .args(["build", "--quiet"])
        .current_dir(root)
        .env(
            "CARGO_TARGET_DIR",
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("scratch-crate-target"),
        )
        .status()
        .expect("invoke `cargo build` on scratch crate");
    assert!(
        status.success(),
        "scratch crate failed to compile against the generated module"
    );
}

/// Invoke `cargo run --quiet` on a scratch binary crate rooted at `root`,
/// asserting the program exits successfully. Used when the consumer's
/// runtime assertions (serde round-trips) must actually execute, not just
/// type-check. Shares the out-of-tree target dir with [`cargo_build_scratch`].
fn cargo_run_scratch(root: &Path) {
    let status = Command::new("cargo")
        .args(["run", "--quiet"])
        .current_dir(root)
        .env(
            "CARGO_TARGET_DIR",
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("scratch-crate-target"),
        )
        .status()
        .expect("invoke `cargo run` on scratch crate");
    assert!(
        status.success(),
        "scratch crate's runtime assertions failed (or it didn't compile)"
    );
}

/// Build a self-contained binary Cargo project around the codegen
/// fixture's generated module. `src/codegen.rs` holds the generated
/// code; `src/main.rs` exercises the public API and serde round-trips at
/// runtime (see [`CODEGEN_CONSUMER`]). The crate is a binary so
/// [`cargo_run_scratch`] can execute the assertions rather than merely
/// compile them.
fn write_codegen_scratch_crate(root: &Path, generated_module_body: &str, jiff_module_body: &str) {
    std::fs::write(
        root.join("Cargo.toml"),
        r#"[package]
name = "codegen-fixture-test"
version = "0.0.0"
edition = "2021"
publish = false

[dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"
chrono = { version = "0.4", features = ["serde"] }
jiff = { version = "0.2", features = ["serde"] }
"#,
    )
    .expect("write Cargo.toml");
    std::fs::create_dir_all(root.join("src")).expect("mkdir src/");
    std::fs::write(root.join("src/codegen.rs"), generated_module_body).expect("write codegen.rs");
    std::fs::write(root.join("src/codegen_jiff.rs"), jiff_module_body)
        .expect("write codegen_jiff.rs");
    std::fs::write(root.join("src/main.rs"), CODEGEN_CONSUMER).expect("write main.rs");
}

/// Consumer-side program that constructs and round-trips the generated
/// codegen-fixture types. Lives outside the generated module so the
/// writer's output stays purely schema-derived. Asserts at runtime so a
/// behavioral codegen regression (wrong `ifabsent` default, dropped
/// `#[serde(rename)]` on a keyword variant/field) fails the test even
/// though the code still compiles.
const CODEGEN_CONSUMER: &str = r##"
#![allow(dead_code, unused_variables)]

mod codegen;
mod codegen_jiff;

fn main() {
    // jiff wire contract: RFC 3339 timestamps with a trailing Z, ISO
    // 8601 dates — byte-compatible with what the chrono mapping emits.
    let event = codegen_jiff::Event {
        id: codegen_jiff::EventId("e1".to_string()),
        at: "2026-01-02T03:04:05Z".parse().expect("parse timestamp"),
        day: "2026-01-02".parse().expect("parse date"),
    };
    let event_json = serde_json::to_value(&event).expect("serialize jiff event");
    assert_eq!(event_json["at"], "2026-01-02T03:04:05Z", "timestamps stay RFC 3339 with Z");
    assert_eq!(event_json["day"], "2026-01-02", "dates stay ISO 8601");
    let back: codegen_jiff::Event = serde_json::from_value(event_json).expect("deserialize");
    assert_eq!(back, event, "jiff round-trip is lossless");

    // Constructor: required `label` only; optional/multivalued fields
    // default, and the `ifabsent` field initializes to its enum default.
    let q = codegen::Question::new("Why is the sky blue?".to_string());
    assert!(q.was_generated_by.is_none(), "optional class field defaults to None");
    assert!(q.was_derived_from.is_empty(), "multivalued field defaults to empty");
    assert_eq!(q.status, codegen::ItemStatus::planned, "ifabsent default applied by ctor");

    // An enum that lists no values holds any string.
    let tagged: codegen::Tagged = serde_json::from_str(r#"{"others":["x y"],"either":"z"}"#)
        .expect("any string is a value");
    assert_eq!(tagged.tag, "any at all", "its `ifabsent` is a default");
    assert_eq!(tagged.others, ["x y"]);
    assert_eq!(
        serde_json::to_value(&tagged).expect("serialize Tagged")["either"],
        "z",
        "a union reads it past the branch it does not fit"
    );

    // Keyword-escaped fields construct via their raw idents and rename to
    // the original wire names under serde.
    let kw = codegen::Keyworded {
        id: codegen::KeywordedId("k1".to_string()),
        r#type: Some("scalar".to_string()),
        r#move: Some("castle".to_string()),
        r#virtual: None,
        noted: None,
    };
    let kw_json = serde_json::to_string(&kw).expect("serialize Keyworded");
    assert!(kw_json.contains("\"type\""), "field `r#type` renames to wire `type`");
    assert!(kw_json.contains("\"move\""), "field `r#move` renames to wire `move`");
    let kw_back: codegen::Keyworded =
        serde_json::from_str(&kw_json).expect("deserialize Keyworded");
    assert_eq!(kw_back.r#type.as_deref(), Some("scalar"), "keyword field round-trips");

    // ifabsent default: an absent `status` deserializes to the default.
    let q_default: codegen::Question =
        serde_json::from_str(r#"{"label":"x"}"#).expect("deserialize Question without status");
    assert_eq!(
        q_default.status,
        codegen::ItemStatus::planned,
        "absent `status` deserializes to the `ifabsent` enum default"
    );
    let q_null: codegen::Question = serde_json::from_str(r#"{"label":"x","status":null}"#)
        .expect("a defaulted slot set to null is absent, as LinkML reads it");
    assert_eq!(q_null.status, codegen::ItemStatus::planned, "null reads as the default");

    // Scalar ifabsent defaults: each field renders as the bare Rust type
    // and is constructed here so every scalar default is actually compiled.
    let cfg = codegen::ServiceConfig {
        port: 9090,
        ratio: 0.5,
        scale: 4.0,
        prefix: "db".to_string(),
        enabled: false,
        verbose: true,
        weight: 0.5,
        flag_text: "maybe".to_string(),
        tags: Vec::new(),
        stages: Vec::new(),
        // Custom-type ranges compile as their primitives: a `typeof` chain
        // as `i64`, a root type as the `String` its `base` names.
        score: Some(7),
        note: Some("free text".to_string()),
    };
    let cfg_json = serde_json::to_string(&cfg).expect("serialize ServiceConfig");
    let cfg_back: codegen::ServiceConfig =
        serde_json::from_str(&cfg_json).expect("ServiceConfig deserializes");
    assert_eq!(cfg_back, cfg, "an empty defaulted list reads back empty, not as its default");
    // An empty object deserializes every field to its `ifabsent` literal.
    let cfg_default: codegen::ServiceConfig =
        serde_json::from_str("{}").expect("deserialize ServiceConfig with no fields");
    assert_eq!(
        codegen::ServiceConfig::default(),
        cfg_default,
        "`Default` holds what an empty record reads as"
    );
    assert_eq!(cfg_default.port, 8080, "int ifabsent default");
    assert_eq!(cfg_default.ratio, 1.0, "float ifabsent default");
    assert_eq!(cfg_default.scale, 2.0, "whole-number double ifabsent default");
    assert_eq!(cfg_default.prefix, "svc", "string ifabsent default");
    assert!(cfg_default.enabled, "boolean true ifabsent default");
    assert!(!cfg_default.verbose, "boolean false ifabsent default");
    assert_eq!(cfg_default.weight, 3.0, "an int form at a float range");
    assert_eq!(cfg_default.flag_text, "true", "a boolean spelling at a string range");
    assert_eq!(cfg_default.tags, ["new"], "a list's default is its one element");
    assert_eq!(cfg_default.stages, [codegen::ItemStatus::planned], "a list of enum values");
    let cfg_null: codegen::ServiceConfig =
        serde_json::from_str(r#"{"tags":null}"#).expect("an optional list set to null is absent");
    assert_eq!(cfg_null.tags, ["new"], "null reads as the list's default");
    serde_json::from_str::<codegen::ServiceConfig>(r#"{"stages":null}"#)
        .expect_err("a required list set to null is refused");

    // Keyword permissible value serializes back to its original wire name.
    let v = codegen::ItemStatus::r#virtual;
    assert_eq!(
        serde_json::to_string(&v).expect("serialize variant"),
        "\"virtual\"",
        "keyword enum variant renames to wire `virtual`"
    );

    // Space-sanitized permissible value round-trips through its wire name.
    let dirty: codegen::ItemStatus =
        serde_json::from_str("\"in progress\"").expect("deserialize dirty variant");
    assert_eq!(
        dirty,
        codegen::ItemStatus::in_progress,
        "`in progress` wire value maps to the sanitized variant"
    );

    // Designated union: the generated deserializer dispatches on the
    // designator value, so a record naming `Sink` builds the Sink
    // variant even though Lamp's all-optional shape would fit first
    // under the shape fallback — and the designator key is peeked, not
    // consumed, so the variant struct keeps its own field.
    let fixture: codegen::WorkshopFixture =
        serde_json::from_str(r#"{"designator":"Sink","basin":"steel"}"#)
            .expect("designated union deserializes");
    let codegen::WorkshopFixture::Sink(sink) = &fixture else {
        panic!("the designator must pick the variant, not the first fitting shape");
    };
    assert_eq!(sink.basin.as_deref(), Some("steel"), "payload survives dispatch");
    assert_eq!(
        sink.designator.as_deref(),
        Some("Sink"),
        "the struct field still owns the designator value"
    );
    let wire = serde_json::to_string(&fixture).expect("serialize designated union");
    assert_eq!(
        wire.matches("designator").count(),
        1,
        "one owner, one key on the wire: {wire}"
    );
    let _back: codegen::WorkshopFixture =
        serde_json::from_str(&wire).expect("designated union round-trips");

    // CURIE and bare-local spellings resolve like the loader's
    // matching: Sink's class_uri mints at `ex:basin_unit`, so both the
    // CURIE and the bare word the default prefix expands name it.
    for spelling in ["ex:basin_unit", "basin_unit"] {
        let fixture: codegen::WorkshopFixture =
            serde_json::from_str(&format!(r#"{{"designator":"{spelling}"}}"#))
                .unwrap_or_else(|e| panic!("`{spelling}` names Sink like the loader says: {e}"));
        assert!(
            matches!(fixture, codegen::WorkshopFixture::Sink(_)),
            "`{spelling}` names the class"
        );
    }

    // A present-but-non-string designator can name nothing; the union
    // errors rather than letting shape guess, as the loader refuses.
    assert!(
        serde_json::from_str::<codegen::WorkshopFixture>(r#"{"designator":null,"lumen":5}"#)
            .is_err(),
        "a null designator is refused, never shape-guessed"
    );

    // Absent designator: shape decides, as under `untagged`.
    let fixture: codegen::WorkshopFixture =
        serde_json::from_str(r#"{"lumen":5}"#).expect("shape fallback");
    assert!(
        matches!(fixture, codegen::WorkshopFixture::Lamp(_)),
        "an absent designator falls back to shape"
    );

    // An unresolvable designator at a union is an error, as the loader
    // refuses the record rather than guessing.
    assert!(
        serde_json::from_str::<codegen::WorkshopFixture>(r#"{"designator":"Basket"}"#).is_err(),
        "a designator naming nothing must not be guessed around"
    );

    // Designated subclass hierarchy: the PenKind enum dispatches on the
    // designator by name or CURIE, and an absent or unanswerable value
    // falls back to shape — the loader keeps the declared class there.
    let pen: codegen::PenKind =
        serde_json::from_str(r#"{"designator":"InkPen","cartridge":"long"}"#)
            .expect("kind designator");
    let codegen::PenKind::InkPen(ink) = &pen else {
        panic!("the designator picks the concrete class, not the first fitting shape");
    };
    assert_eq!(ink.cartridge.as_deref(), Some("long"), "payload survives dispatch");
    let pen: codegen::PenKind =
        serde_json::from_str(r#"{"designator":"ex:InkPen"}"#).expect("kind CURIE designator");
    assert!(matches!(pen, codegen::PenKind::InkPen(_)), "a CURIE names the class");
    assert!(
        serde_json::from_str::<codegen::PenKind>(r#"{"designator":"Quill"}"#).is_ok(),
        "an unanswerable kind designator falls back to shape, never an error"
    );

    // A union over the designated Pen hierarchy: the trait member's
    // variant wraps PenKind, and a subclass designation dispatches
    // through both layers.
    let gear: codegen::WorkshopGear =
        serde_json::from_str(r#"{"designator":"BallPen","tip":"fine"}"#)
            .expect("subclass designator through a union");
    let codegen::WorkshopGear::Pen(pen) = &gear else {
        panic!("the designator picks the trait member");
    };
    assert!(
        matches!(pen, codegen::PenKind::BallPen(_)),
        "and the member's Kind enum picks the concrete class"
    );
    let gear: codegen::WorkshopGear =
        serde_json::from_str(r#"{"designator":"Lamp","lumen":3}"#).expect("leaf member");
    assert!(
        matches!(gear, codegen::WorkshopGear::Lamp(_)),
        "a leaf member's own name names it"
    );

    // The parent itself has no struct: designating it exactly is an
    // error naming the limit, never a silent retype into whichever
    // subclass shape fits first.
    let parent = serde_json::from_str::<codegen::WorkshopGear>(
        r#"{"designator":"Pen","cartridge":"converter"}"#,
    );
    assert!(
        parent.is_err(),
        "designating the abstract parent is refused, not shape-guessed; got: {parent:?}"
    );

    // The undesignated trait-member union resolves by shape through
    // nested untagged enums: a record only QuestionFormation fits lands
    // there, not in the all-optional Lamp.
    let history: codegen::WorkshopHistory = serde_json::from_str(
        r#"{"prompt":"why","completedAt":"2024-01-01T00:00:00Z"}"#,
    )
    .expect("shape reaches through the nested Kind enum");
    assert!(
        matches!(
            &history,
            codegen::WorkshopHistory::Activity(codegen::ActivityKind::QuestionFormation(_))
        ),
        "shape picks the concrete descendant; got: {history:?}"
    );

    // any_of union: a `wasDerivedFrom` entry round-trips untagged.
    let mut q2 = codegen::Question::new("derived".to_string());
    q2.was_derived_from
        .push(codegen::QuestionWasDerivedFrom::Question(Box::new(
            codegen::Question::new("source".to_string()),
        )));
    let q2_json = serde_json::to_string(&q2).expect("serialize Question with union");
    let q2_back: codegen::Question =
        serde_json::from_str(&q2_json).expect("deserialize Question with union");
    assert_eq!(q2_back.was_derived_from.len(), 1, "any_of union round-trips");

    // Keyword-named type: the class `move` is `pub struct r#move` and the
    // enum `type` is `pub enum r#type`. Constructing them here proves the
    // type-name escaping is consistent across definition and references.
    let m = codegen::r#move {
        caption: "castle short".to_string(),
        kind: Some(codegen::r#type::tactical),
    };
    let m_json = serde_json::to_string(&m).expect("serialize keyword-named type");
    let m_back: codegen::r#move =
        serde_json::from_str(&m_json).expect("deserialize keyword-named type");
    assert_eq!(m_back.caption, "castle short", "keyword-named struct round-trips");

    // The keyword-named class is referenced as a field range on
    // `Keyworded.noted` -> `Option<Box<r#move>>`. Construct through that
    // reference site to prove the escaped ident matches the definition.
    let kw2 = codegen::Keyworded {
        id: codegen::KeywordedId("k2".to_string()),
        r#type: None,
        r#move: None,
        r#virtual: None,
        noted: Some(Box::new(m)),
    };
    assert!(kw2.noted.is_some(), "keyword-named class usable as a field range");

    // A reference holds the target's id type, and a descendant's id
    // converts into an ancestor's to fill a reference to the ancestor.
    let person = codegen::PersonId("p1".to_string());
    let assignment = codegen::Assignment {
        ticket: codegen::TicketId(42),
        assignee: Some(person.clone().into()),
        reviewers: vec![person],
    };
    let assignment_json = serde_json::to_value(&assignment).expect("serialize Assignment");
    assert_eq!(
        assignment_json,
        serde_json::json!({"ticket": 42, "assignee": "p1", "reviewers": ["p1"]}),
        "references serialize as bare ids"
    );
    let assignment_back: codegen::Assignment =
        serde_json::from_value(assignment_json).expect("deserialize Assignment");
    assert_eq!(assignment_back, assignment, "references round-trip");

    // A dict-held collection reads LinkML's keyed mapping into whole
    // records: the key fills each record's id, a bare value its one other
    // slot, and a null an empty record.
    let empty = codegen::Roster::new(codegen::RosterId("r0".to_string()));
    assert!(empty.members.is_empty() && empty.shelves.is_empty(), "the constructor starts maps empty");
    let roster: codegen::Roster = serde_json::from_value(serde_json::json!({
        "rosterId": "r1",
        "members": {"p1": {"givenName": "Ada"}, "p2": "Grace", "p3": null},
        "shelves": {"s1": {"label": "Top"}}
    }))
    .expect("deserialize Roster");
    let p2 = &roster.members[&codegen::PersonId("p2".to_string())];
    assert_eq!(p2.agent_id, codegen::PersonId("p2".to_string()), "the key fills the id");
    assert_eq!(p2.given_name.as_deref(), Some("Grace"), "a bare value fills the open slot");
    assert_eq!(roster.members.len(), 3, "a null entry is an empty record");
    assert_eq!(roster.shelves["s1"].code, "s1", "a key-only class is keyed by its key");
    let roster_json = serde_json::to_value(&roster).expect("serialize Roster");
    assert_eq!(
        roster_json["members"]["p1"],
        serde_json::json!({"givenName": "Ada"}),
        "the id stays in the key"
    );
    let roster_back: codegen::Roster =
        serde_json::from_value(roster_json).expect("deserialize serialized Roster");
    assert_eq!(roster_back, roster, "dict collections round-trip");
    let nulls: codegen::Roster = serde_json::from_value(serde_json::json!({
        "rosterId": "r2", "members": null, "shelves": null
    }))
    .expect("a dict collection set to null is absent, as LinkML reads it");
    assert!(nulls.members.is_empty(), "null members read as an empty map");
    assert!(nulls.shelves.is_empty(), "null shelves read as an empty map");
    for (slot, register) in [
        ("entrants", serde_json::json!({"registerId": "g1", "entrants": null, "codes": ["c"]})),
        ("codes", serde_json::json!({"registerId": "g1", "entrants": {}, "codes": null})),
    ] {
        assert!(
            serde_json::from_value::<codegen::Register>(register).is_err(),
            "a required `{slot}` set to null is a required slot left out"
        );
    }
    for (slot, register) in [
        ("entrants", serde_json::json!({"registerId": "g1", "codes": ["c"]})),
        ("codes", serde_json::json!({"registerId": "g1", "entrants": {}})),
    ] {
        let err = serde_json::from_value::<codegen::Register>(register)
            .expect_err("a required collection left out is refused");
        assert!(
            err.to_string().contains(&format!("missing field `{slot}`")),
            "the refusal names `{slot}`; got: {err}"
        );
    }
    let bare = codegen::Register::new(
        Vec::new(),
        std::collections::BTreeMap::new(),
        codegen::RegisterId("g0".to_string()),
    );
    let bare_json = serde_json::to_value(&bare).expect("serialize Register");
    assert_eq!(
        bare_json,
        serde_json::json!({"registerId": "g0", "entrants": {}, "codes": []}),
        "empty required collections are written, so the output reads back"
    );
    let bare_back: codegen::Register =
        serde_json::from_value(bare_json).expect("deserialize serialized Register");
    assert_eq!(bare_back, bare, "empty required collections round-trip");

    // A union read by shape: a record that leaves out a member's required
    // collection is not that member, so it reads as the next one it fits.
    let plate: codegen::FittingKind = serde_json::from_value(serde_json::json!({"note": "n"}))
        .expect("a fitting with no holes fits Plate");
    assert!(
        matches!(plate, codegen::FittingKind::Plate(_)),
        "a Bracket requires its holes; got: {plate:?}"
    );
    let bracket: codegen::FittingKind =
        serde_json::from_value(serde_json::json!({"note": "n", "holes": [3]}))
            .expect("a fitting with holes fits Bracket");
    assert!(
        matches!(bracket, codegen::FittingKind::Bracket(_)),
        "holes make a Bracket; got: {bracket:?}"
    );

    // A slot ranging over a trait nothing implements holds no value, and
    // one in the data is refused.
    let holder: codegen::Holder =
        serde_json::from_str("{}").expect("deserialize a Holder with nothing held");
    assert_eq!(holder.pending, None);
    assert!(holder.archetypes.is_empty());
    let nulls: codegen::Holder = serde_json::from_str(r#"{"pending": null, "archetypes": null}"#)
        .expect("a list set to null is absent, as LinkML reads it");
    assert!(nulls.pending.is_none(), "a null pending reads as none");
    assert!(nulls.archetypes.is_empty(), "null archetypes read as an empty list");
    assert!(
        serde_json::from_str::<codegen::Holder>(r#"{"pending": {"note": "x"}}"#).is_err(),
        "no class implements Pending, so no value can be read as one"
    );
}
"##;

/// Build a self-contained Cargo project around the generated module.
/// `src/scimantic.rs` holds the generated code; `src/lib.rs` exercises
/// the public API by constructing a `Question` value, ensuring the
/// generated struct's fields and visibility round-trip through a
/// downstream consumer.
fn write_scratch_crate(root: &Path, generated_module_body: &str) {
    std::fs::write(
        root.join("Cargo.toml"),
        r#"[package]
name = "scimantic-codegen-test"
version = "0.0.0"
edition = "2021"
publish = false

[dependencies]
serde = { version = "1", features = ["derive"] }
chrono = { version = "0.4", features = ["serde"] }
"#,
    )
    .expect("write Cargo.toml");
    std::fs::create_dir_all(root.join("src")).expect("mkdir src/");
    std::fs::write(root.join("src/scimantic.rs"), generated_module_body)
        .expect("write scimantic.rs");
    std::fs::write(root.join("src/lib.rs"), CONSUMER_SMOKE).expect("write lib.rs");
}

/// Consumer-side smoke that uses the generated types. Lives inside the
/// test crate rather than the generated module so the writer's output
/// stays purely schema-derived. If this fails to compile, the writer
/// emitted a struct shape that no downstream consumer can actually use.
const CONSUMER_SMOKE: &str = r#"
#![allow(dead_code, unused_variables)]

pub mod scimantic;

/// Constructs a `Question` value via struct literal. Every reachable
/// field must be named explicitly — extra fields would error
/// "unknown field" and missing fields would error "missing struct
/// field". The test asserts only that this function compiles; it
/// isn't called.
pub fn make_a_question() -> scimantic::Question {
    scimantic::Question {
        // `label` is `required: true` on the global slot, so it's
        // emitted as bare `String`, not `Option<String>`.
        label: "Why is the sky blue?".to_string(),
        was_generated_by: None,
        was_derived_from: vec![],
        was_attributed_to: None,
        motivates: vec![],
    }
}

/// Construct via `Default::default()`. Every field of `Question` is
/// either `Option<T>`, `Vec<T>`, or a required primitive that's itself
/// `Default` (`String`), so the writer's conservative Default analysis
/// should derive `Default` on `Question`. If this fails to compile,
/// the analysis incorrectly declined to derive `Default`.
pub fn make_default_question() -> scimantic::Question {
    scimantic::Question::default()
}

/// Two equal `Question` values compare equal under the derived
/// `PartialEq`. Forces the writer to actually emit `PartialEq` on the
/// struct, not just claim it in the doc comment.
pub fn questions_compare_equal() -> bool {
    let a = make_a_question();
    let b = make_a_question();
    a == b
}

/// Construct a `Question` via the generated `new` constructor: pass
/// only required fields, expect optional / multivalued ones to default.
/// If the writer adds a new optional field to the schema, this call
/// site continues to compile — the schema-evolution-stable contract
/// the slice-6.9 constructor exists for.
pub fn make_question_via_constructor() -> scimantic::Question {
    let q = scimantic::Question::new("Why is the sky blue?".to_string());
    assert!(q.was_generated_by.is_none());
    assert!(q.was_derived_from.is_empty());
    q
}
"#;
