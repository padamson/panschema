# Feature 64: Data Store Generator

**Feature:** `panschema generate` writes the persistence layer of a service:
a repository trait for each kind of record in the schema, and an
implementation of those traits for Postgres.

**User Story:** As the author of a service whose records are defined by a
LinkML schema, I want the code that reads and writes them generated from that
schema, so that adding a slot changes one file and the SQL never disagrees
with the tables.

**Related:** [ADR-016](../adr/016-generating-a-data-store-and-a-service.md) (the
decisions behind this), [Feature 24](24-postgres-ddl-writer.md) (the tables),
[Feature 39](39-schema-diff-and-migration-generation.md) (migrations),
[Feature 65](65-service-generator.md) (the handlers that call these traits),
[Feature 66](66-operations-in-the-openapi-output.md) (the example schema).

**Approach:** Vertical Slicing with Outside-In TDD

---

## The shape

The examples use
[feature 66's schema](66-operations-in-the-openapi-output.md#the-example-schema):
a `Depot` is the `tree_root` and holds `Shipment`s, `Product`s, and
`Carrier`s; a `Shipment` holds `Parcel`s, which have identifiers, and
`Note`s, which do not; and each `Parcel` names a `Product`.

### Manifest

```toml
[generate.depot]
rust = "crates/app/src/generated/depot.rs"
postgres = "crates/db/src/generated/depot.sql"

[generate.depot.data_store]
driver = "tokio-postgres"
types = "crate::generated::depot"
traits = "crates/app/src/generated/data_store.rs"
traits_path = "app::generated::data_store"
postgres_types = "app::generated::depot"
output = "crates/db/src/generated/data_store.rs"
```

`types` and `postgres_types` are the Rust paths at which each generated file
finds the record types, and `traits_path` is where the implementation finds
the traits. A service in one crate sets them all to paths in that crate.

### Traits

```rust
pub trait DataStore: Clone + Send + Sync + 'static {
    type Unit: UnitOfWork;

    /// Start a unit of work acting for one depot.
    fn begin(&self, scope: &DepotId)
        -> impl Future<Output = Result<Self::Unit, DataStoreError>> + Send;
}

pub trait UnitOfWork: Shipments + Parcels + Products + Carriers + Send {
    fn commit(self) -> impl Future<Output = Result<(), DataStoreError>> + Send;
}

pub trait Shipments {
    fn shipment(&mut self, id: &ShipmentId)
        -> impl Future<Output = Result<Option<Shipment>, DataStoreError>> + Send;
    fn shipments(&mut self, page: Page<ShipmentId>)
        -> impl Future<Output = Result<Listing<Shipment>, DataStoreError>> + Send;
    fn create_shipment(&mut self, shipment: NewShipment)
        -> impl Future<Output = Result<Created<Shipment>, DataStoreError>> + Send;
    fn update_shipment(&mut self, id: &ShipmentId, revision: i64, change: ShipmentUpdate)
        -> impl Future<Output = Result<Shipment, DataStoreError>> + Send;
    fn delete_shipment(&mut self, id: &ShipmentId, revision: i64)
        -> impl Future<Output = Result<(), DataStoreError>> + Send;
}
```

Every method of `Parcels` also takes the holding `ShipmentId`, and its SQL
filters on it, so a parcel of another shipment is not found. The parcel
record itself does not carry its holder.
This is the intended surface, not a frozen one. Slice 1 settles how a unit
of work owns its connection.

### Which records get a repository

- **A record with an identifier** that a root holds, directly or through
  another record, gets one. The holder is the class whose row its holder
  column names.
- **A root with an identifier** gets one too, limited to the root record the
  unit of work acts for.
- **A part with no identifier** has no repository. Nothing can name it, so it
  is written and read with the record that holds it. Its table has a generated
  key that the Rust type does not show, and the store keeps track of it.
- **A class with no table** gets none, and `generate` says so, with the
  reason the `postgres` output gives.
- **Three shapes get none yet, and `generate` names each class it leaves
  out:** a class named by a `key` rather than an identifier, whose references
  would have to be looked up; a class that one holder has in two collections,
  whose row does not say which; and a class that holds itself, directly or
  through others.

### Reading

A record comes back whole, with the parts it holds inline, since that is what
the schema says the record is. Parts are fetched by one query per collection,
not one per record. A listing is ordered by identifier and paged by the last
identifier seen. LinkML treats a multivalued slot as unordered unless it says
otherwise, so parts come back in identifier order too, and a schema that
cares about order gives the part a position.

### Writing

- **Creating a record writes the parts inside it**, in one transaction.
- **Creating it again is harmless.** The client chooses identifiers, so a
  create that is repeated with the same content returns the stored record. The
  comparison ignores the order of parts and references, and compares times at
  the microsecond Postgres stores. It covers what the caller sent, so a parcel
  someone else has added since does not count as a difference. A create whose
  identifier is taken by different content is an error carrying the stored
  record. If the identifier belongs to a record the caller may not see, the
  error says only that it is taken.
- **An update replaces the record's own slots and leaves out its identified
  parts.** They have revisions of their own, and change through their own
  repository. Two people editing different parcels of one shipment do not
  conflict, and adding a parcel does not change the shipment's revision.
- **An update compares and bumps the revision in one statement.** A stale
  revision is an error carrying the current record.
- **A column the server assigns is `NOT NULL`**, starting at revision 1 or the
  current time, so every stored record has a revision to compare.
- **A list of references that names one record twice is refused**, naming the
  slot. The linking table cannot hold the pair twice.
- **A reference is read before it is written**, under the same scope. A
  reference to a record the caller cannot see fails the same way as one to a
  record that does not exist. Foreign keys do not do this (ADR-016,
  decision 8).
- **Deleting a record deletes the parts it holds.** A record that others
  still refer to is not deleted, and the error names what refers to it.

`NewShipment` and `ShipmentUpdate` leave out every slot marked
`server_assigned`, so no caller can set one.

### Scope

`begin` opens a transaction and sets `app.depot_id` for its length. The
setting's name comes from the root's table and key, so the row-level security
policies can use the same one. A schema with two roots gets one `begin` for
each. A root with no identifier (one record for the whole deployment) has
nothing to scope by, and its `begin` takes no argument.

---

## Vertical Slices

### Slice 1: One flat record, end to end

**Status:** Not Started

**User Value:** A service reads, lists, creates, updates, and deletes one kind
of record through generated code, against a real database.

**Acceptance Criteria:**
- [ ] `panschema generate` writes the trait file and the Postgres file a
  `[generate.<name>.data_store]` section names, and `--check` reports either one
  as drifted when its bytes differ.
- [ ] An unknown `driver`, or a section missing a required key, is refused
  before any output is written.
- [ ] The generated files compile in a crate that depends on
  `tokio-postgres`, `serde`, and the chosen time crate, and in two crates
  where only one of them depends on `tokio-postgres`.
- [ ] Against a real Postgres loaded with the generated DDL, a record that is
  created and then read is equal to the one written, with times at microsecond
  precision, for a class carrying
  each scalar type, an enum, a list of scalars, and an absent optional slot.
- [ ] Creating a record twice with the same content, one time carrying
  nanoseconds included, succeeds both times and
  stores one row. With different content, the second create fails and returns
  the stored record.
- [ ] An update with the current revision stores the change and returns the
  record with its revision increased by one. With an older revision it
  changes nothing and returns the current record.
- [ ] Of two concurrent updates from one revision, exactly one succeeds.
- [ ] A slot marked `server_assigned` cannot be set through a create or an
  update.
- [ ] Listing pages through every record once, in identifier order, with no
  record repeated or missed at a page boundary.
- [ ] A unit of work that is dropped without a commit leaves nothing written,
  and its connection can be used again.
- [ ] A schema whose class has the same name as something the data store
  generates (`DataStore`, `Page`, or `Listing`, say) either generates files
  that compile, or is refused before any output is written with a message
  naming the class.
- [ ] The `postgres` output is byte for byte what it was before its table and
  column rules moved.

**Notes:**
- Needs `integer` slots to be `bigint` columns, which is its own change to
  the `postgres` output and lands first. Without it, every query that binds
  an integer fails when it runs.
- An enum is bound and read as text with a cast, and an identifier through
  its inner string, so the record types carry no driver traits.
- Start with a spike on how a unit of work owns its connection.
  `tokio_postgres::Transaction` borrows its client and rolls back when
  dropped, which is wanted, but a borrowed transaction is awkward behind a
  trait. The connection pool is the service's choice, so the generated code
  takes connections through a small trait and names no pool.
- A class whose slots name no `revision` has no revision argument, and its
  updates always apply. Feature 66 says how a request asks for that.

### Slice 2: Parts and references

**Status:** Not Started

**User Value:** Records that hold other records, and refer to them, are stored
without any hand-written joins.

**Acceptance Criteria:**
- [ ] A shipment created with parcels inside it is read back with the same
  parcels, and reading a page of shipments runs a number of queries that does
  not grow with the number of shipments.
- [ ] A parcel can be created, updated, and deleted on its own, and the
  shipment's revision does not change.
- [ ] A parcel read, updated, or deleted under another shipment is not found,
  and is unchanged.
- [ ] A create repeated with its parcels or references in another order
  returns the stored record.
- [ ] A list of references that repeats one fails, naming the slot, and writes
  nothing.
- [ ] A schema with one of the shapes the store leaves out generates the rest,
  and names each class it left out and why.
- [ ] An update to a shipment has no way to name its parcels.
- [ ] A list of references is stored and read back, and an update replaces it.
- [ ] A part with no identifier is stored, replaced, and deleted with the
  record that holds it.
- [ ] Creating or updating a record that refers to one that does not exist
  fails, naming the slot, and writes nothing.
- [ ] Deleting a shipment deletes its parcels. Deleting a product that a
  parcel names fails and says what refers to it.
- [ ] Breaking a unique key fails with an error naming the key.

**Notes:**
- Needs each unique key scoped to its holder in the `postgres` output. A
  table-wide key rejects valid records: two shipments could not both hold a
  parcel of the same product.

### Slice 3: Scope

**Status:** Not Started

**User Value:** One database serves many tenants, and no generated query can
cross between them.

**Acceptance Criteria:**
- [ ] With row-level security policies in place, a unit of work for one depot
  cannot read, list, update, or delete another depot's records, or the parts
  inside them, for any repository in the schema.
- [ ] Creating or updating a record that refers to another depot's record
  fails exactly as it does for one that does not exist.
- [ ] Creating a record whose identifier another depot already uses fails
  without revealing anything about that record.
- [ ] A created record belongs to the depot the unit of work acts for, and no
  argument can say otherwise.
- [ ] After a unit of work ends, the next one on the same connection sees only
  its own depot's records.
- [ ] A class held by two roots is stored under the root its unit of work
  acts for.

**Notes:**
- Needs the policies, which the `postgres` output does not write yet. They
  have a spec of their own.
- That spec has to change how a part with no identifier is stored. `note` has
  only its key and its text today, so a policy can place a note only through
  `shipment_notes`, whose row cannot exist before the note does. Creating one
  would be rejected. A holder column on `note`, as identified parts have,
  would fix it.
- The test has to connect as a role that does not own the tables, since an
  owner bypasses the policies and the test would pass or fail for the wrong
  reason.

---

## Out of scope

- **Soft delete, filters, and custom sort orders.** Each waits for a consumer
  that needs it.
- **Queries that join or aggregate across records.** The service writes those
  against its own connection.
- **Applying DDL or migrations.** That stays with the migration runner
  (ADR-010).
- **`is_a` hierarchies and `any_of` references.** The `postgres` output gives
  those classes no table yet, so the store reports them.
- **Other drivers.** A second one is another emitter over the same mapping.

## Testing

- `syn` parses every generated file, and the scratch-crate test compiles both
  of them.
- The behavior criteria run against a real Postgres, in the job that already
  applies the generated DDL to one. A mocked driver would not catch a wrong
  cast or a missing constraint.
- The DDL is compared before and after the mapping moves, over every fixture
  schema.

---

## Slice Priority and Dependencies

| Slice | Priority | Depends On | Status |
|-------|----------|------------|--------|
| Slice 1 | Must Have | `bigint` for `integer` slots, feature 66 slice 1 (`server_assigned`), feature 39 slice 4a | Not Started |
| Slice 2 | Must Have | Slice 1, unique keys scoped to their holder | Not Started |
| Slice 3 | Must Have | Slice 2, row-level security policies | Not Started |

---

## Definition of Done

- [ ] All acceptance criteria are met and all slices are marked Completed
- [ ] All tests pass: `cargo nextest run`
- [ ] Library documentation is complete with examples: `cargo doc`
- [ ] No formatting errors or clippy warnings
- [ ] README.md, CHANGELOG.md, `docs/linkml-coverage.md`, and the shipped
  skill are updated
