# Feature 39: Schema Diff and Migration Generation

**Feature:** Two new commands. `panschema diff` reports what changed
between two versions of a schema, as a semantic, format-agnostic delta with
a compatibility verdict. `panschema migrate` writes what changed in the
database as a versioned Postgres migration a migration runner can apply.

**User Story:** As an author whose LinkML schema is the source of truth for
generated Rust types and generated SQL DDL, I want editing the schema to
produce the migration that moves an existing database to match it — so that
evolving the model does not require me to hand-author DDL I don't know how
to write, and so a reviewer can see the change in schema terms before
seeing it in SQL.

**Related ADRs:** [ADR-010](../adr/010-migrations-as-versioned-artifacts.md)
(the declarative source / versioned artifact hybrid, and the append-only
rule that follows from a checksumming runner; see *Constraints* below) and
[ADR-016](../adr/016-generating-a-data-store-and-a-service.md), decision 9
(what a migration is compared against).

**Approach:** Vertical Slicing with Outside-In TDD.

**Scope boundary:** panschema generates migration *files*. It never
connects to a database to apply them, and never gains an apply/rollback
command — applying is the migration runner's job, and keeping that boundary
means there is no destructive command here to confuse with the generator.
A migration moves existing data where the schema says how, as a declared
rename or default does. Where it does not, panschema writes the rest of the
migration and marks the part a person has to fill in (Slice 6).

---

## Prior Art

Researched 2026-07-28. The mechanics of "diff two schema states, emit a
versioned migration" are mature prior art, and it is worth being precise
about what is and is not new, so this feature borrows designs instead of
reinventing them.

**Not novel — the diff-and-plan pipeline.** Atlas names this shape
"Versioned Migration Authoring": load current state, compare against
desired state, write a new migration script. `sqldef` and Stripe's
`pg-schema-diff` do the equivalent for Postgres. Rust has three attempts —
`pgmold`, `renovate`, and `postgres_migrator` (which shells out to the
Python `migra` binary rather than diffing itself). None has meaningful
adoption, so reuse-by-dependency is unattractive, but their designs are
worth copying.

**Not novel — model-driven desired state.** Atlas has first-party
providers reflecting SQLAlchemy, Django, GORM, Prisma, EF Core and others
to DDL, and Diesel CLI's `migration generate --diff-schema` diffs its
`schema.rs` against a live database. Every one of these projects a
*storage-shaped* model, though: the input already describes tables and
columns.

**Novel — a semantic model as the desired state.** No verified prior art
takes a domain modeling language as the input side. LinkML in particular
has nothing: its CLI surface is 45 `gen-*` commands plus seven others, with
no diff, compare, or migrate; `linkml-runtime` has no schema-comparison
primitive across its utility modules; the `linkml` GitHub organization has
no diff/migration/evolution repository; and `linkml-diff`, `linkml-compare`,
`linkml-migrate` and similar names are unclaimed on PyPI. `gen-sqlddl`
emits `CREATE` only — zero `ALTER`. The nearest adjacent tool,
`linkml-map`, lists "database migrations (one version of a schema to
another)" as a use case, but its transformation spec is authored by hand:
no command derives one from two schemas, and its SQL compiler does
rebuild-and-copy (`CREATE TABLE` plus `INSERT … SELECT`) rather than
`ALTER`. `linkml-dataops` has a differ, but over instance data.

So the delta layer is greenfield as well as the projection layer. LinkML's
contribution is a stable metamodel to diff over, and existing deprecation
metaslots that can carry rename intent (see Slice 5).

**The workflow to match: Django and Alembic.** In both, the author edits the
model and a command writes the migration. They differ in what they compare
against:

| | Compares the models with | Then |
|---|---|---|
| [Django](https://docs.djangoproject.com/en/stable/topics/migrations/) | Its own migration files | `migrate` applies them |
| [Alembic](https://alembic.sqlalchemy.org/en/latest/autogenerate.html) | A live database | `upgrade` applies them |
| panschema | A state file beside the migrations | `refinery` applies them |

panschema follows Django, since ADR-010 rules out a database connection. The
commands line up like this:

| Django | panschema |
|---|---|
| `makemigrations` | `panschema migrate` |
| `makemigrations --check` | `panschema migrate --check` |
| `makemigrations --empty` | `panschema migrate --empty <name>` |
| `migrate` | the migration runner |
| `migrate <earlier>` (reversing) | none: `refinery` has no undo, so a fix is a new migration |

Alembic reports a renamed table or column as a drop and an add, and says a
person must always review what it writes. Slice 5 improves on the first, and
the second holds here too.

**Universal posture worth adopting:** every tool in this space positions a
generated migration as a reviewable draft, never an authoritative artifact.
This feature should say the same thing in its own docs rather than implying
the output is trustworthy unreviewed.

---

## Constraints

These come from how a checksumming migration runner actually behaves, and
they are what make a naive "regenerate the DDL each time" design unsafe.

**Applied migrations are immutable, to the byte.** A runner in this family
hashes each migration's name, version, and *raw* SQL text with no
normalization, stores the hash, and compares on every run. A trailing
newline, a CRLF line ending, or a regenerated timestamp comment changes the
hash. The default behaviour on mismatch is to abort the whole run before
applying anything. Therefore: emitted migrations are append-only immutable
artifacts. The generator must never rewrite a file it has already emitted,
must never re-emit the full schema as a replacement, and must emit nothing
non-deterministic — no timestamps, no tool-version banners, no
iteration-order-dependent output.

**Tolerating a mismatch is worse than failing on one.** The runner's
"ignore divergence" setting downgrades the abort to a log line and then
*skips* the migration, leaving the database on the old schema while the
model says otherwise. Silent drift, permanently. The docs this feature adds
must steer consumers away from that setting, and must note that the
runner's *CLI* ships with the opposite default from its library.

**Appending is safe; inserting is not.** A new migration whose version is
at or below the highest already-applied version is rejected. So the
generator may only ever append the next version, and must never renumber.
A non-contiguous prefix exists for out-of-order insertion if that is ever
needed.

**A new enum value cannot be used in the transaction that adds it**
([`ALTER TYPE`](https://www.postgresql.org/docs/current/sql-altertype.html)).
A change that adds a value and also writes it to rows takes two migrations,
and a runner set to group all its migrations into one transaction still fails.

**No non-transactional statements.** Every migration is wrapped in a
transaction and there is no opt-out, so `CREATE INDEX CONCURRENTLY` and
similar cannot appear in generated output. A request for per-migration
opt-out was closed as not-planned upstream. This is a hard ceiling on
zero-downtime index builds and should be stated, not worked around.

---

## Design: two commands, two comparisons

`diff` is about the *schema*; `migrate` is about the *database*. Each
compares two values and renders the difference, the same
`Reader → IR → Writer` shape the project already uses.

The split follows prior art (Atlas separates `schema diff` from
`migrate diff`), but it earns its place for two better reasons. First,
`diff` is format-agnostic and useful to consumers who generate only Rust or
only SHACL and have no database at all — it also fulfils the "comparison"
promise already in the project's own one-line description, which currently
has nothing behind it. Second, it quarantines the hardest problem:
`diff` never has to *resolve* rename-versus-drop/add, because reporting the
ambiguity is a correct answer for a report. Only `migrate` must commit to an
interpretation, so only `migrate` needs the hint mechanism — which lets the
diff side ship complete while that design is still being argued.

---

### What each command compares

`diff` compares two schemas. `migrate` compares two sets of tables, because
the tables can change when the schema does not: a panschema release that
stores an `integer` slot as `bigint`, scopes a unique key to its holder, or
starts writing row-level security policies changes every consumer's database.
Comparing schemas would report no change.

The tables are the relational mapping of ADR-016, decision 4: tables,
columns, keys, constraints, enum types, and policies, as one value. `migrate`
saves it as `panschema-state.json` in the migrations directory, and the next
run compares the schema's tables with that file. It also records:

- **The last migration's file name and a hash of it, on one line.** Two
  branches that each add a migration then always conflict when they merge,
  even when they changed different tables.
- **The renames already applied**, so a declaration left in the schema after
  its migration is not mistaken for a misspelled one.

`migrate` still reads the schema for what tables cannot say: which name
replaced which, and which default an existing row should take.

### Who writes what

| Change | Migration |
|---|---|
| New class, optional slot, or enum value; a loosened constraint | Generated |
| A change in the tables from a panschema upgrade | Generated |
| New or changed row-level security policy | Generated |
| Declared rename | Generated, keeping the data |
| New required slot with an `ifabsent` default | Generated; existing rows take the default |
| New `server_assigned` slot | Generated; existing rows take revision 1, or the time of the migration |
| One value becoming a list; a conversion that loses nothing, such as an integer to a string | Generated, moving the data |
| Removed class, slot, or enum value | Generated only when data loss is allowed |
| Tightened constraint | Generated; it fails to apply, changing nothing, if a row breaks it |
| New required slot with no default; a lossy conversion; a split or merged slot; a part moved to another holder | Generated around a gap that a person fills |

---

## Vertical Slices

### Slice 1: `migrate` emits the initial migration

**Status:** Complete

**Priority:** Must Have

**User Value:** A consumer whose schema has never been applied to a
database gets its first migration file, in the layout a runner expects,
without hand-writing DDL or hand-naming files.

**Acceptance Criteria:**
- [x] `panschema migrate --schema <file> --migrations <dir>` writes the
  schema's full DDL as the first versioned migration in that directory, and
  reports the path it wrote.
- [x] The emitted file's name carries a version and a descriptive name in
  the layout a versioned runner discovers, and the version is the first.
- [x] Running the same command twice against an unchanged schema is a
  no-op that reports the migration already exists — it does not write a
  second file and does not rewrite the first.
- [x] The emitted SQL is byte-identical across runs and across machines:
  regenerating into an empty directory from the same schema produces the
  same bytes, with no timestamp, tool version, or other varying content.
- [x] Emitting into a directory that already contains migrations refuses
  rather than guessing, and says the directory is not empty.
- [x] A manifest can declare a migrations directory for a schema, so a
  manifest-driven run emits migrations alongside its other outputs.
- [x] `--help` states that the command writes files and never connects to
  a database.
- [x] ADR 010 records the declarative-source / versioned-artifact hybrid
  and the append-only immutability rule.

**Notes:**
- The DDL body is the existing Postgres projection; this slice is about
  file identity, determinism, and refusal behaviour, not new SQL.
- A consumer whose database already exists (tables created by some other
  tool) needs a baseline story — adopt-existing-database is deliberately
  out of scope here and is called out in *Open Questions*.
- **"A manifest-driven run" is `panschema migrate` with no `--schema`, not
  `generate`.** The manifest declares the directory in the same
  `[generate.<name>]` block as every other output, but `generate` skips the
  key. Folding an append-only artifact into the regenerate-everything
  command would make either `generate` refuse on its second run or docs
  builds append migrations as a side effect. ADR 010 decision 4 records the
  reasoning.
- The refusal and the no-op are distinguished by content, not by filename
  alone: a directory holding exactly the migration this schema would write,
  byte for byte, is the no-op; anything else refuses.

---

### Slice 2: `diff` reports a semantic schema delta

**Status:** Not started — the writer prerequisite is cleared; one consumer
prerequisite remains

> **Cleared.** These slices were parked behind Postgres writer coverage:
> feature 24 skipped every class with a multivalued slot, which on real
> consumer schemas meant most of the model got no table. Slices 4 and 5 of
> that feature fixed it, and both schemas now project every class.
>
> **Still open, and it is not a writer problem.** A delta engine designed
> before any consumer has cut over is designed against a schema nothing
> consumes yet. More concretely, the scope change below can only be settled
> against a real database.
>
> Adopt-existing-database is listed under *Open Questions* as deliberately
> out of scope. The consumer this feature exists for already has tables,
> named differently from what the schema projects (singular versus plural),
> plus tables the schema will never own. For them a baseline is the only
> route in, so it needs to become a slice rather than stay a question — and
> what that slice has to do depends on what the cutover actually finds.

**Priority:** Must Have

**User Value:** An author can see what changed between two versions of a
schema in schema terms — classes, slots, enums, ranges, cardinality — for
any schema, whether or not a database is involved.

**Acceptance Criteria:**
- [ ] `panschema diff <old> <new>` reports the structural delta between two
  schema files: elements added, removed, and changed, naming the element
  and, for a change, what differed.
- [ ] The delta covers classes, slots (including inherited and mixed-in
  effective slots), enums and their permissible values, types, and
  slot-level facets (range, cardinality, required, pattern, bounds).
- [ ] Comparing a schema against itself reports no changes and exits zero.
- [ ] The old side can be named as a version-control reference rather than
  a file, so an author can diff the working tree against a released tag.
- [ ] A removed element and an added element that look like a rename are
  reported as a possible rename, without the report committing to that
  interpretation.
- [ ] Both a human-readable report and a machine-readable form are
  available, so the delta can be consumed by other tooling.
- [ ] Reading either side through the shared load path means an unreadable
  or invalid schema fails the same way it does elsewhere.

**Notes:**
- Format-agnostic by construction: both sides are read to the IR first, so
  a Turtle ontology and a LinkML YAML file are comparable.
- Extracting a schema at a version-control reference reuses the existing
  extraction the publish pipeline already performs.

---

### Slice 3: `diff` classifies compatibility

**Status:** Not started

**Priority:** Should Have

**User Value:** A CI job, or an author choosing a version bump, gets a
verdict rather than a list — is this change safe for consumers, safe for
existing data, or breaking?

**Acceptance Criteria:**
- [ ] Each change in the delta carries a classification: compatible,
  breaking for consumers of generated artifacts, or breaking for existing
  data.
- [ ] The report states the strongest classification present as an overall
  verdict.
- [ ] `--strict` exits non-zero when any breaking change is present, so a
  CI job can gate on it.
- [ ] The verdict names the version bump it implies, in the same vocabulary
  the release command already accepts.
- [ ] A change whose compatibility cannot be determined is reported as
  such rather than silently classified as safe.

**Notes:**
- Widening a range or adding an optional slot is compatible; narrowing,
  removing, or making something required is not. Enum value removal breaks
  data; enum value addition does not.
- This is the diagnostic half of what the roadmap has carried as "schema
  diff / compatibility checks".

---

### Slice 4a: `migrate` saves the tables

**Status:** Complete

**Priority:** Must Have

**User Value:** A database created today can be migrated later, because the
tables it was created with are on record.

**Acceptance Criteria:**
- [x] `panschema migrate` writes the state file beside the first migration.
- [x] A directory whose one migration came from Slice 1 and has no state file
  gains one when the schema still produces that migration, byte for byte.
  Otherwise the command refuses and says why, naming a panschema release
  that can write the file.
- [x] A state file that does not match the migration beside it is refused.
- [x] The state file is byte-identical across runs and machines.
- [x] Two branches that each add a migration conflict in the state file when
  merged.

**Notes:**
- 0.8.0 is the release the refusal names. The tables it generates are the
  ones 0.7 did, except where a class's `slot_usage` states `required:
  false` or `multivalued: false` over an inherited `true`, which 0.7
  ignored. The refusal for that case says how to record the tables anyway.
- Releases before 0.7 generated other tables for some schemas, and a
  hand-written migration beside the first changes them in a way panschema
  cannot see, so those directories are refused.
- This ships in a release before any change to the generated tables
  (`bigint`, unique keys scoped to their holder, policies). After such a
  change the first migration no longer comes out the same, and a consumer
  with a database would have no way to record what it holds.
- Needs the relational mapping of ADR-016, decision 4. That refactor can land
  before the data store, since the DDL has to come out unchanged.

---

### Slice 4b: `migrate` emits an incremental migration

**Status:** Not started

**Priority:** Must Have

**User Value:** Editing the schema, or upgrading panschema, produces the next
migration: the statements that move an existing database to the new tables,
instead of requiring the author to write them.

**Acceptance Criteria:**

*Finding the change*
- [ ] `panschema migrate` writes one new migration, versioned one above the
  highest in the directory, holding only what changed since the last one, and
  updates the state file. Where Postgres needs a commit in between, it writes
  as many as it takes, in order.
- [ ] Tables that change because panschema changed, with the schema
  untouched, produce a migration.
- [ ] An unchanged schema emits no migration and says so.
- [ ] `migrate --check` writes nothing, and exits non-zero when a migration
  is missing or two share a version, so CI catches a schema change committed
  without one and a bad merge.

*Writing it*
- [ ] Every change in the table under *Who writes what* that is marked
  generated, renames aside, projects to its statements.
- [ ] A run that includes a change it cannot write, or one that destroys data
  without being allowed to, is refused whole. It names each such change,
  writes no migration, and leaves the state file as it was, so the next run
  reports the same changes.
- [ ] A policy that changed is replaced in the same migration as the tables
  it depends on.
- [ ] The report names a migration that the previous version of a generated
  service could not run against (a removed column, say), so it can be applied
  after that version is gone.
- [ ] Existing migration files are never modified or renumbered.
- [ ] No statement needs to run outside a transaction.

*Proving it, against a real Postgres*
- [ ] Applying every migration in order gives the same catalog, policies
  included and column order aside, as applying the head schema's full DDL to
  an empty database.
- [ ] Each kind of change is also applied to a database that already holds
  rows. The rows survive with their values, or the migration fails and changes
  nothing.

**Notes:**
- The equivalence check compares introspected catalog state, not DDL text, so
  it is immune to formatting churn. Prior art (Atlas, and one Rust tool) does
  this by replaying onto a throwaway database; this reuses the project's
  existing real-Postgres apply harness. It cannot see a migration that fails
  or loses data on real rows, which is why the seeded check stands beside it.
- An `ifabsent` default is what LinkML says an absent value means, so giving
  it to rows that predate the slot follows the schema.
- A column the server assigns becomes `NOT NULL` (feature 64). Rows that
  predate it get revision 1 and the time of the migration.
- An index built inside a transaction blocks writes to its table until it is
  done. That matters on a large table, and the guide has to say so.

---

### Slice 5: renames are declared, not guessed

**Status:** Not started

**Priority:** Must Have

**User Value:** Renaming a slot or class preserves its data instead of
dropping and recreating it, because the author declares the rename in the
schema and the generator honors it.

**Acceptance Criteria:**
- [ ] A rename declared in the schema projects to a rename statement, for a
  class, a slot, and an enum value, and the data survives the migration.
- [ ] Everything named after the old name follows: holder columns, linking
  tables, constraints, and policies.
- [ ] Without a declaration, a removed element plus an added element remains
  a drop and an add, so it is withheld as data loss (Slice 4b). The message
  shows the declaration that would make it a rename.
- [ ] `diff` surfaces the possible-rename case (Slice 2) with the same
  declaration.
- [ ] A declaration that names an element which does not exist on the
  relevant side is reported as an error rather than ignored, unless the state
  file records that rename as applied.
- [ ] Data preservation is verified by seeding rows into the replayed
  database and confirming they survive with their values intact.

**Notes:**
- Hint annotations are chosen over interactive prompts: prompts cannot work
  in CI, and a hint carried in the schema survives regeneration. Prior art
  for both exists (`sqldef` uses in-file annotations; Atlas prompts).
- LinkML already defines `deprecated`,
  `deprecated_element_has_exact_replacement`, and
  `deprecated_element_has_possible_replacement`. The exact-replacement
  metaslot is the natural carrier but is single-valued with a
  `uriorcurie` range and has no inverse, so whether to use it directly or
  carry the hint in `annotations` is an *Open Question* to settle before
  this slice.
- Catalog equivalence passes identically for a rename that keeps the data and
  a drop and add that destroys it, since both reach the same tables. Only the
  seeded rows tell them apart.

---

### Slice 6: the changes a schema cannot explain

**Status:** Not started

**Priority:** Must Have

**User Value:** When only a person knows what should happen to existing rows,
they write that part alone, and nothing can be deployed until they have.

**Acceptance Criteria:**
- [ ] A change in the last row of *Who writes what* produces a migration with
  the generated statements in order and a marked gap that says what is needed
  ("give every `shipment` row a `weight`").
- [ ] A migration whose gap is unfilled fails to apply and changes nothing,
  on an empty database too.
- [ ] `migrate --check` fails while a gap is unfilled, naming the file.
- [ ] Filling the gap is not reported as drift, and the next run numbers its
  migration after it.
- [ ] `migrate --empty <name>` writes an empty migration with the next
  version, for a data fix that goes with no schema change.
- [ ] A hand-written migration in the directory, with or without `--empty`,
  is left alone, and the next generated one is numbered after it.

**Notes:**
- A new required slot with no default becomes: add the column as nullable,
  the gap, then set it `NOT NULL`. The gap raises an error until it is
  replaced.
- Hand-written migrations are for data, and for tables the schema does not
  own. One that alters a generated table makes the state file wrong, and
  panschema cannot see that without a database. The guide gives a CI check for
  it: apply the migrations to one database and the full DDL to another, and
  compare them.
- Where the tables use `FORCE ROW LEVEL SECURITY`, a data fix run by the
  tables' owner sees only the rows the policies allow, and can update nothing
  without failing. The migration role needs `BYPASSRLS`.

---

## Slice Priority and Dependencies

| Slice | Priority | Depends On | Status |
|-------|----------|------------|--------|
| Slice 1: initial migration | Must Have | — | Complete |
| Slice 2: semantic schema delta | Must Have | — (independent of 1) | Not started |
| Slice 3: compatibility classification | Should Have | Slice 2 | Not started |
| Slice 4a: saved tables | Must Have | Slice 1, the relational mapping (ADR-016) | Not started |
| Slice 4b: incremental migration | Must Have | Slice 4a | Not started |
| Slice 5: declared renames | Must Have | Slice 4b | Not started |
| Slice 6: changes a schema cannot explain | Must Have | Slice 4b | Not started |

A database that holds real data needs Slices 4a to 6. Before that, the first
migration can be regenerated and the database rebuilt.

---

## Things to Watch

- **Determinism is a test obligation, not a hope.** Any map iteration,
  hash ordering, or set traversal that reaches emitted output will produce
  files that differ between runs and break a checksumming runner on the
  next deploy. The byte-identity criterion in Slice 1 is the guard, and it
  needs to stay green as later slices add statement kinds.
- **The expressiveness ceiling is real.** A delta can describe changes the
  DDL projection cannot express, exactly as a model-driven tool's
  generated migrations are limited to what the model can say. The
  loud-about-gaps convention applies: report the unsupported change, name
  the element, never drop it silently.
- **The generated migration is a draft.** Docs should say so plainly, in
  line with how every comparable tool positions its output.
- **Consumer-facing runner pitfalls belong in the guide**, since they will
  bite users of this feature even though they are not panschema bugs: the
  ignore-divergence setting causing silent drift, the runner CLI's default
  differing from its library's, and the inability to run statements
  outside a transaction.

## Open Questions

- **Where does the rename hint live** — an existing LinkML deprecation
  metaslot, or an annotation? The existing metaslot is semantically apt but
  single-valued and `uriorcurie`-ranged, pointing at a URI rather than a
  slot name, with no inverse.
- **Adopting an existing database.** A consumer whose tables were created
  by another tool needs a baseline migration that records "the schema is
  already at version N" without re-applying it. Prior art calls this a
  baseline; it is unaddressed here.
- **Should `migrate` ever be allowed to emit a squashed replacement?** One
  Rust tool offers a compaction command that rewrites history into a single
  migration. That directly conflicts with a checksumming runner, so the
  default answer is no — but a fresh-start-before-first-deploy case may
  justify it behind an explicit flag.
