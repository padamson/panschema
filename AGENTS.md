# AGENTS.md

This file provides guidance for coding agents working on the panschema project. Claude Code reads it through the `@AGENTS.md` import in `CLAUDE.md`; Gemini CLI reads it through `.gemini/settings.json`.

## Project Overview

**panschema** is a universal CLI for schema conversion, documentation, verification, and comparison. Think of it as pandoc for data modeling — supporting OWL, LinkML, JSON Schema, and more.

**Current Status:** v0.7.0 — the RDF outputs agree with LinkML and with `verify`: SHACL node shapes are the class IRIs, closed as `gen-shacl` closes them, and bound what `verify` checks (cardinality, `any_of` unions, enum-triggered rules, a reference's class, a custom type's datatype, `pattern`, and bounds); the OWL and SHACL name only the schema's own terms, declare custom types as `rdfs:Datatype`s, and declare a borrowed slot term by its type alone. `panschema-model` checks instance data, a dataset or one record (`validate_record`), `verify --entry` and `--message-format json` test a manifest's claims, and `mixin: true` is modeled. From v0.6.0, `mdbook-panschema editions` publishes the editions a schema's book declares, each a book directory on `main` covering a span of releases and built from the edge with one pinned toolchain; the toolbar names the editions and lists every version's schema docs by edition, and `mdbook-panschema` exits 2 when a command cannot run. From v0.5.0, a release is a tag push (`[publishing].versions` and `current` may be read from the tags) and every instance graph names its dataset, version, and schema; `{dataset}` writes one file per dataset; `linkml_schema` and `linkml_data` write a dependency's merged schema and its data. A check that finds something exits 1 and a command that cannot run exits 2. On v0.4.0's `panschema-model` crate (schema and instance models, resolution, element identity, rules, diagnostics; no RDF, template, CLI, or async dependency), `verify` with structured findings, schema-declared slot semantics, and the 2D graph component; the v0.3.0 schema package manager (`fetch`/`fetch --check`/`publish`, `path:` and `github:` sources); and the v0.2.0 Reader/Writer architecture (OWL/Turtle + LinkML-YAML in; HTML, RDF/OWL family, graph JSON, Rust, Postgres DDL, SHACL, JSON Schema, OpenAPI out).

## Build Commands

```bash
cargo build                    # Debug build
cargo build --release          # Release build
cargo test                     # Run tests (standard)
cargo nextest run              # Run tests (recommended, faster)
cargo fmt                      # Format code
cargo fmt -- --check           # Check formatting
cargo clippy --all-targets --all-features -- -D warnings  # Lint
```

## Project Structure

This is a Cargo workspace with three members (`panschema`, `panschema-model`, `panschema-viz`);
the `mdbook-panschema` binary ships from the `panschema` crate. The layout
below groups modules by role rather than
listing every file — see `panschema/src/` for the full set.

```
panschema/                        # workspace root
├── .github/workflows/            # CI (test.yml) and release (release.yml)
├── panschema/                    # main crate — CLI + readers + writers
│   ├── src/
│   │   ├── main.rs               # CLI entry (generate, init, add, release, fetch, verify, migrate, publish, serve, completions, styleguide)
│   │   ├── bin/mdbook_panschema.rs  # second binary: mdbook-panschema (mdbook.rs + mdbook_assets/)
│   │   ├── io.rs                 # Writer trait + FormatRegistry (re-exports the model crate's Reader)
│   │   ├── owl_reader.rs         # OWL/Turtle → IR (owl_model.rs: reader types)
│   │   ├── html_writer.rs        # IR → HTML documentation
│   │   ├── rdf_serializers.rs    # IR → OWL/TTL/JSON-LD/RDF-XML/N-Triples + SHACL graph (owl_writer.rs, shacl_writer.rs)
│   │   ├── graph_writer.rs       # IR → graph JSON (consumed by panschema-viz)
│   │   ├── rust_writer.rs        # IR → Rust structs/enums
│   │   ├── postgres_writer.rs    # IR → Postgres DDL
│   │   ├── load.rs               # loads a schema for the commands and prints the model's load warnings
│   │   ├── source.rs, cache.rs, lockfile.rs, manifest.rs, publish.rs  # release + publish pipeline
│   │   └── server.rs, components.rs, labels.rs                        # dev server + component preview
│   ├── templates/                # Askama HTML templates + components/
│   └── tests/
│       ├── fixtures/reference.ttl  # reference ontology for testing
│       ├── e2e/                  # browser tests with Playwright (mdbook.rs: toolbar-link tests)
│       ├── integration/          # CLI integration tests
│       ├── properties.rs         # generated-schema property tests
│       └── skill_docs.rs         # keeps the shipped agent skill true to the code
├── panschema-model/              # the LinkML model as its own published crate; no format, template, CLI, or async library
│   ├── src/
│   │   ├── io.rs                 # Reader trait, IoError, ReaderLookup
│   │   ├── linkml.rs             # LinkML IR (SchemaDefinition, ClassDefinition, ...)
│   │   ├── linkml_resolve.rs     # is_a / mixin / slot_usage resolution, effective cardinality, element IRIs
│   │   ├── instances.rs          # instance model: records from LinkML data, anchor expansion, record IRIs
│   │   ├── primitives.rs         # scalar kinds and their parsing
│   │   ├── defaults.rs           # the default a slot's `ifabsent` states
│   │   ├── rules.rs              # class rules and permissible-value matching
│   │   ├── validate.rs           # instance data against the schema: the checks `verify --data` runs
│   │   ├── diagnostics.rs        # load, projection, and cross-graph diagnostics as values
│   │   ├── import_resolve.rs     # `imports:` resolution + merge; returns its warnings
│   │   └── yaml_reader.rs        # LinkML YAML → IR
│   └── tests/fixtures/       # sample, imports, and shelved schemas; both crates' tests read them
├── panschema-viz/                # WASM force-graph visualization (embedded in HTML output)
├── docs/                         # adr/, features/, templates/, ROADMAP.md, linkml-coverage.md
├── scripts/                      # mutants.sh, dev-install.sh, ...
├── CHANGELOG.md                  # Keep updated with changes
├── README.md                     # User-facing documentation
└── WHY.md                        # Project motivation/vision
```

## Architecture

panschema uses a Reader/Writer architecture with LinkML as the internal representation:

```
Input File → Reader → LinkML IR → Writer → Output
```

The LinkML IR, its resolver, the YAML reader, and the `Reader` trait live in
`panschema-model`; `panschema` re-exports them at their old paths.
`FormatRegistry` (io.rs) holds every reader and writer. Readers cover
OWL/Turtle and LinkML YAML; writers cover HTML, the RDF/OWL family (Turtle,
JSON-LD, RDF/XML, N-Triples), graph JSON, Rust, Postgres DDL, and SHACL. One
concrete path — OWL/Turtle in, HTML out — is `OwlReader → SchemaDefinition →
HtmlWriter`; any reader pairs with any writer.

## Design principle

Pick the option most idiomatic for both LinkML and the format being written.

- **LinkML decides what a construct means.** panschema reads and projects a
  construct the way LinkML's reference implementation does. Settle a
  question by measuring that implementation with a probe in `conformance/`,
  not by arguing from the docs.
- **The target decides how the meaning is spelled.** Generated Rust is what a
  Rust author would write by hand for that meaning, generated DDL what a
  Postgres author would, and so on. LinkML's own generators are the first
  place to look, since they have already made most of these calls.
- **Size is not the tiebreaker.** A smaller diff or a cheaper slice is no
  reason to ship a less idiomatic shape. When the idiomatic one is bigger,
  slice it.

## Reference Ontology

The reference ontology at `panschema/tests/fixtures/reference.ttl` is used for testing and serves as the canonical example.

## Development Methodology

- **TDD First:** Write tests before implementation
- **Vertical Slicing:** Deliver features end-to-end in testable slices
- **Walking Skeleton:** Start with simplest valuable feature

## Code Quality Requirements

All code must pass before merge:
- `cargo fmt --check` - no formatting errors
- `cargo clippy --all-targets --all-features -- -D warnings` - no warnings
- `cargo test` / `cargo nextest run` - all tests pass
- `cargo doc` - documentation builds cleanly

Pre-commit hooks enforce these automatically.

## Feature Development Process

1. Create feature spec in `docs/features/` using template
2. Define vertical slices with acceptance criteria
3. Implement slice-by-slice with TDD
4. Update CHANGELOG.md and README.md
5. Document architectural decisions in `docs/adr/`

## CI/CD

- **Testing:** Runs on Linux, macOS, Windows via GitHub Actions
- **Releases:** Triggered by git tags (v*.*.*), builds cross-platform binaries
- **Dependabot:** Weekly updates for Cargo and GitHub Actions
- **Recovering a push that skipped CI:** `gh workflow run test.yml --ref main`.
  `Skill version guard` compares nothing on a manual run, so when the skipped
  commits touch `skills/`, check by hand that `metadata.version` moved:
  `git diff <last-tested-sha> HEAD -- skills/`

## Agent skills

`.claude/skills/panschema-dev/` is the contributor skill: the design
principle worked out per writer, the checklist for carrying a LinkML
construct through every writer, the test oracles, and the gate, viz,
release, and supply-chain mechanics. It is tracked, and Claude Code loads
it in every session here. `skills/panschema-usage/` is the skill panschema
ships to schema authors.

The e2e tier is written against `playwright-rs`, and that crate ships a
skill for it. It is a pinned dependency like any other: `skills-lock.json`
(committed) records the source and a content hash, and `npx skills add`
fetches the content into `.claude/skills/` (some CLI versions put the copy
under `.agents/` and link it from there). Both paths are gitignored, so run
the install once after cloning, from a plain terminal — Claude Code's own
sandbox denies writes under `.claude/skills/`, and the CLI exits 2 there
without installing anything:

```bash
npx skills add padamson/playwright-rust -s playwright-rs-usage -a claude-code -y
```

Verify with `ls -l .claude/skills/`: one entry, `playwright-rs-usage`, a
directory or a link into `.agents/skills/`. Claude Code auto-loads only that
path, so a missing entry means the skill is installed but invisible. Refresh
with `npx skills
update -p` (project scope; the prompt defaults to Global) and confirm by
reading `metadata.version` from the installed `SKILL.md` — the success
message is not evidence.

## Manual checks

What a session cannot check and the person reviewing the work can. A
hand-off before a commit names each one that applies, as its command and
what a pass looks like; CI is the backstop, not the plan.

**From a plain terminal** (the sandbox blocks these):

- The pre-commit hook, once per clone: `prek install --overwrite`. A pass
  is `.git/hooks/pre-commit` with `# File generated by prek` as its second
  line.
- The `playwright-rs-usage` skill, once per clone and on each refresh
  (Agent skills, above). A pass is its entry in `ls -l .claude/skills/` and
  the `metadata.version` you expect in its `SKILL.md`.
- An edit to the contributor skill under `.claude/skills/panschema-dev/` or
  to `.claude/settings.json`: the sandbox denies writes to both, so make
  the edit in an editor. For the settings, a pass is `/sandbox` in a new
  session showing the change.
- A `playwright-rs` bump that changes its Playwright version: the session
  cannot download the new driver, so e2e fails at launch with
  `ServerNotFound` until you run

  ```bash
  cargo install playwright-rs --features cli && playwright-rs install
  ```

  A pass is the e2e tier launching its browser again.
- The real-Postgres apply test (`postgres_apply_*`, ignored by default),
  after a Postgres writer change. The sandbox denies `podman machine`, so
  point `testcontainers` at the Podman socket yourself (`podman machine
  start` first if it is stopped):

  ```bash
  export DOCKER_HOST="unix://$(podman machine inspect | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["ConnectionInfo"]["PodmanSocket"]["Path"])')"
  cargo nextest run -p panschema --features dev --run-ignored=only -E 'test(postgres_apply)'
  ```

  A pass is every `postgres_apply` test green. CI runs it in the
  `postgres-apply` job either way.
- A new public API's rustdoc: `cargo doc --open`, since `open` is blocked
  in the sandbox.

**Not from a session at all**, changed on github.com or crates.io: the
Dependabot merge App and its secrets, the rules and required checks on
`main`, the crates.io trusted publishers for `panschema` and
`panschema-model`, and Dependabot and code-scanning alerts.

**By eye:**

- Prose a reader will act on: the CHANGELOG entry, the README,
  `docs/linkml-coverage.md`, and the shipped skill under
  `skills/panschema-usage/`. The skill version guard checks the bump, not
  that the prose is still true. An entry states a shape in placeholders
  (`<prefix>/<slot>`), and gives an example only where the text explains the
  names in it; a fixture's names mean nothing to a reader.
- A change to the HTML writer, a template, or `panschema-viz`: run
  `./scripts/dev-install.sh`, then `panschema serve --schema
  panschema/tests/fixtures/reference.ttl` and look at the page and the
  graph at `http://127.0.0.1:3000/`. The e2e tier checks what the page
  does, not how it looks.
- A workflow change: the first run of the changed job on GitHub, since
  nothing local runs it. A job that fires only on a tag, a schedule, or a
  Dependabot PR waits for that event, or for a `workflow_dispatch` where it
  has one.

## Key Files to Know

- [WHY.md](WHY.md) - Project motivation and vision
- [docs/ROADMAP.md](docs/ROADMAP.md) - Feature roadmap and release plan
- [docs/adr/003-linkml-as-internal-representation.md](docs/adr/003-linkml-as-internal-representation.md) - IR architecture
- [docs/adr/004-reader-writer-architecture.md](docs/adr/004-reader-writer-architecture.md) - Reader/Writer design
- [docs/features/03-reader-writer-architecture.md](docs/features/03-reader-writer-architecture.md) - Feature spec
