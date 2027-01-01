# ADR-016: Generating a Data Store and a Service

## Status

Proposed (2026-12-24). To be implemented, in this order, by
[feature 66](../features/66-operations-in-the-openapi-output.md),
[feature 64](../features/64-data-store-generator.md), and
[feature 65](../features/65-service-generator.md). Extends
[ADR-011](011-panschema-model-crate-boundary.md) with two more crates, and
amends [ADR-010](010-migrations-as-versioned-artifacts.md) on what a migration
is compared against (decision 9).

## Context

A service whose records are defined by a LinkML schema can generate its Rust
types, its Postgres DDL, and its OpenAPI components today, and can check a
record against the schema's rules with `panschema-model`. The code between
those is still written by hand: the SQL that reads and writes each record,
and the route and handler for each operation. Both restate facts the schema
already holds (which columns a class has, which records belong to which,
which fields are required), and a hand-written copy drifts from the schema.

LinkML does not go this far. Its generators stop at types, ORM models, and
DDL (`gen-pydantic`, `gen-sqla`, `gen-sqlddl`), and it has no notion of an
operation. So the meaning of a record still comes from LinkML, but which
operations exist is panschema's to define.

The goal is that a LinkML schema is the only place a service's data is
modeled, with no SQL, route, or record type written by hand. That is more
than converting between modeling languages, which is what
[WHY.md](../../WHY.md) says panschema is for. This decision widens the scope
on purpose, and keeps the wider part in crates of its own.

### What the writers give a data store to work with

These come from running `generate` for `postgres` and `rust` on the
[example schema](../features/66-operations-in-the-openapi-output.md#the-example-schema)
at `b746bfa`:

- A part with an identifier names its direct holder: `parcel.shipment_id`,
  and no `parcel.depot_id`.
- A part without one (`Note`) gets a table keyed by a generated `uuid`, and a
  linking table (`shipment_notes`) to its holder. The generated Rust `Note`
  has no such key, so the store has to manage it.
- A multivalued reference is a linking table (`shipment_related`).
- A unique key covers the whole table. `UNIQUE ("product_id")` on `parcel`
  means two shipments cannot both hold a parcel of one product.
- An `integer` slot is an `integer` column, and an `i64` in the Rust.
- `revision`, `created_at`, and `updated_at` are ordinary nullable columns.

Adding a second `tree_root`, `Network`, that also holds `Carrier`s gives
`carrier` one nullable column for each root and a `CHECK` that at most one is
set.

Two more facts come from reading code and documentation, not from output:

- [`postgres-types`](https://docs.rs/postgres-types/latest/postgres_types/trait.ToSql.html)
  maps `i64` to `BIGINT` and only `i32` to `INT`, so binding the generated
  field to the generated column fails.
- The rules for table and column names are private to the Postgres writer.

### What existing tools cover

- **HTTP.** [`openapi-to-rust`](https://github.com/gpu-cli/openapi-to-rust)
  and [`oas3-gen`](https://docs.rs/crate/oas3-gen/latest) generate `axum`
  traits and routers from an OpenAPI document. Both need `paths`, which the
  `openapi` output does not write.
- **Persistence.** [Cornucopia](https://docs.rs/crate/cornucopia/1.0.0)
  generates typed functions from SQL that someone writes.
  [`sqlx-gen`](https://docs.rs/crate/sqlx-gen/0.5.9) generates basic
  operations on one table, for `sqlx` only. We found nothing that reads and
  writes a whole nested record.

We tried `openapi-to-rust` 0.12.0 on an earlier form of the example schema,
without `Note` or the annotations, and with the paths of one resource written
by hand. The trial is not in the repository; feature 65's first slice repeats
it as tests.

- The generated service compiled, both with its own record types and with
  panschema's put in their place. With panschema's, it answered `422` for a
  bad enum value, a missing field, and an unknown field, and `400` for
  malformed JSON, all as problem+json.
- Handlers receive the path, `If-Match`, and the body, but nothing that says
  who is asking.
- It drops a response's `ETag`, even when the document declares one.
- A `tower` layer around the router fixes both. In a test with concurrent
  requests, it passed each caller's root record in through a task-local, and
  the handler's `ETag` out the same way.

## Decision

**1. Two tiers, split by what they depend on.** The contract tier is plain
SQL and an OpenAPI document. It names no Rust library, and it stays in the
writers and commands that exist: DDL and row-level security policies in the
`postgres` writer, migrations in `migrate`, and paths beside the components
in the `openapi` writer. The code tier is Rust tied to particular libraries.
Rust has no standard database interface, so generated code has to pick a
driver. The contract tier comes first, because a client generator can use it
without the rest.

**2. Two library crates generate the code tier; the `panschema` binary runs
them.** `panschema-datastore` and `panschema-service` depend on
`panschema-model` and on nothing they generate code for, so `tokio-postgres`,
`axum`, and `openapi-to-rust` stay out of panschema's dependency tree.
`panschema` depends on both and calls them from `panschema generate`, which
gives them the manifest, `--check`, and the import handling every other output
has. Both version in lockstep with the other published crates.

**3. The service generator writes handlers, and `openapi-to-rust` writes the
HTTP layer under them.** The service runs `openapi-to-rust`, at a version it
pins, on the document from the `openapi` output. That gives it the router, the
checks on a body's shape, and the response types. panschema generates the
handlers that connect those to the data store, the conversions between the two
sets of record types, and the layer that carries the scope and the `ETag`. The
handlers and the data store meet at repository traits whose signatures use
only the generated record types, so handlers never name a driver. The traits
and their Postgres implementation are separate files, since a layered service
keeps them in different crates.

**4. The relational mapping becomes a value both SQL outputs read.** Tables,
columns, keys, holder columns, and linking tables are computed once, as data,
in `panschema-datastore`. The `postgres` writer renders its DDL from that, and
the store renders its queries from it, so the two cannot disagree on a name.
It does not go in `panschema-model`, because ADR-011 keeps per-format
projection out of that crate. A third user would justify a crate of its own.
Until `panschema-datastore` exists, the mapping is a private module of
`panschema`, `relational`, which depends on no writer, so that it can move.

**5. Generated code is self-contained.** Paging, conversions, and the `ETag`
layer are written into the generated files. There is no panschema runtime
crate to keep in step with the generator. The service does depend on
`panschema-model`, to check records.

**6. The schema says which fields the server assigns.** A slot annotation,
`server_assigned`, takes one of `revision`, `created_at`, or `updated_at`:

```yaml
revision:
  range: integer
  annotations:
    server_assigned: revision
```

Three outputs need this fact, so it belongs in the schema rather than in one
output's manifest section. The store learns which column to compare and bump,
the service knows which field an `ETag` comes from, and the OpenAPI output
marks it `readOnly` and leaves it out of requests. LinkML's own `readonly`
metaslot is described as being for metamodels only, and it cannot say which
role the field plays. The annotation follows [feature
44](../features/44-schema-declared-slot-semantics.md), and moves with that
family if it ever becomes a metamodel extension.

**7. Which operations exist is the manifest's to say.** They follow a
convention, and the manifest lists the exceptions. The shape of an API is a
deployment choice, and the schema's other users should not carry it.

**8. Tenant isolation is the database's job, and references need a check of
their own.** Every unit of work names the root record it acts for, and sets it
for the length of one transaction. Row-level security policies compare each
row against it, so a query that forgets a filter returns nothing. Foreign keys
are the exception: [Postgres checks them without applying row
security](https://www.postgresql.org/docs/current/ddl-rowsecurity.html), so a
write could name another tenant's record and succeed. The store therefore
reads each referenced record, under the policies, before it writes.

**9. A migration is the difference between two sets of tables.** `migrate`
saves the relational mapping (decision 4), policies included, beside the
migrations, and the next migration is what changed since. Comparing schemas
would miss a change that panschema makes itself, such as `bigint` for
`integer`, and the generated queries would then not fit the database. This
keeps ADR-010's rules: nothing connects to a database, and a migration once
written is never rewritten. It departs from ADR-010 in one way. A migration
may move data, when the schema says how (a declared rename or default) or when
a person fills in a marked gap.
[Feature 39](../features/39-schema-diff-and-migration-generation.md) has the
detail.

## Consequences

- A service writes its wiring, its authentication, and the operations no
  schema describes. Everything else is regenerated, and `--check` fails CI
  when it drifts.
- **Four crates publish from one tag, where two do now.** Each new crate's
  first release is a manual publish with a token, and then needs a trusted
  publisher set up on crates.io (ADR-011, decision 5).
- **A generated service depends on a pre-1.0 tool.** The handlers implement
  traits that `openapi-to-rust` generates, so each release of ours names the
  version it was tested with. A change in those traits fails to compile
  rather than misbehaving. If the tool is abandoned, we generate the router
  too, and the document, the data store, and the handlers' logic stay.
- `WHY.md` has to say what panschema is for now that it generates parts of a
  service. It changes when the first generator ships, not before.
- **Some migrations need a person.** A schema does not say what existing rows
  should hold in a new required field, or how to split one field into two.
  panschema writes the statements around that, and the migration fails to
  apply until the gap is filled.
- A service whose database holds real data needs feature 39's incremental
  migrations, renames, and gaps, none of which is built. Changes to the
  generated tables that are already known (`bigint`, unique keys scoped to
  their holder, `NOT NULL` on columns the server assigns, a holder column for
  parts with no identifier, policies) are cheapest before then. They ship
  after `migrate` starts saving its tables, so that a database made earlier
  can still be migrated.
- `integer` columns have to become `bigint` before the store can bind them.
  That changes the DDL of every consumer, so it ships as a breaking change
  with its own CHANGELOG entry.
- A consumer on the synchronous `postgres` crate has to move to
  `tokio-postgres`. The two share value conversions, but not the client API
  that the generated code calls.
- Policies are only as good as the role that connects. A table's owner
  bypasses them, so the service has to connect as another role, or the DDL
  has to say `FORCE ROW LEVEL SECURITY`.
- The store works without policies, but then only the holder it is given
  separates tenants. Generating the policies is separate work in the
  `postgres` writer, and a multi-tenant service should wait for it.
- A visibility rule ("private records are visible to their owner") is not
  derivable from which root holds a record. How a schema or manifest states
  one is left to the policies' own spec.

## Alternatives considered

- **Hand-write the persistence and routes.** The fastest start for one
  service, and the copy this work exists to remove.
- **Existing tools for both layers, and no generators here.** Cornucopia and
  `openapi-to-rust` would leave the SQL, the paths, and the code that maps
  rows to records to write by hand for each resource. Cornucopia fails when a
  query no longer fits the tables, so drift is caught, but the copy remains.
- **Generate the router here too.** No outside tool to depend on, but it
  repeats routing, validation, and error responses that `openapi-to-rust`
  already has. It is the fallback if that tool does not last.
- **PostgREST.** It serves an API straight from Postgres, but its
  [documentation](https://docs.postgrest.org/en/stable/references/api/tables_views.html)
  describes no `ETag` or `If-Match`, so two people's edits can overwrite each
  other.
- **One generator for both layers.** Changing the framework would then touch
  the persistence code, and a service that wants only the store would carry
  the rest.
- **A driver-neutral data store.** It would need an abstraction over drivers
  that the Rust ecosystem does not have. A second driver can be a second emitter
  over the same mapping.
- **`sqlx`.** Its checked queries verify SQL against a live database, which
  adds little when the SQL and the DDL come from one mapping, and it brings
  a larger dependency tree.
- **Separate binaries.** Each would need its own manifest handling,
  `--check`, and release archives.
- **A runtime crate beside each generator**, as `tonic` sits beside
  `tonic-build`. The shared code here is small, and a runtime crate adds a
  version that must match the generator's.
