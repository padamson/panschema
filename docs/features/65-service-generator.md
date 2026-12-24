# Feature 65: Service Generator

**Feature:** `panschema generate` writes the handlers of an HTTP service: the
code between an `axum` router generated from the OpenAPI document and the
generated data store.

**User Story:** As the author of a service whose records are defined by a
LinkML schema, I want each request checked and carried out by generated code,
so that I write only what the schema cannot say.

**Related:** [ADR-016](../adr/016-generating-a-data-store-and-a-service.md) (the
decisions behind this),
[Feature 66](66-operations-in-the-openapi-output.md) (the document, its
operations, and the example schema), [Feature 64](64-data-store-generator.md)
(the traits the handlers call), [Feature 57](57-checking-one-record.md)
(checking a record).

**Approach:** Vertical Slicing with Outside-In TDD

---

## The shape

Two generators run, in this order:

1. `panschema generate` writes the OpenAPI document, the record types, the
   data store, and the handlers.
2. `openapi-to-rust`, at a version the service pins, reads the document and
   writes the router, the checks on a body's shape, the wire types, and a
   trait for each resource. The service runs it. panschema does not.

The handlers implement those traits, so the service compiles only after both
have run, and a mismatch between them is a compile error.

### Manifest

```toml
[generate.depot.service]
framework = "axum"
types = "app::generated::depot"
data_store = "app::generated::data_store"
wire = "crate::generated::http"
output = "crates/api/src/generated/service.rs"
```

`wire` is the Rust path of the module `openapi-to-rust` writes. The
operations come from the manifest's `operations` section (feature 66), so the
handlers and the document cannot list different ones.

### What a handler does

1. Reads the scope, the root record the request acts for.
2. Expands the identifiers to full IRIs.
3. Checks the record against the schema's rules with `panschema-model`, so a
   rule that `verify` enforces on a dataset is enforced on a request. A
   missing `server_assigned` slot is not a finding here, even one the schema
   requires, since the store fills it in after the check. The service embeds
   the merged schema and reads it once, at startup.
4. Converts the wire type to the record type, and calls the data store.
5. Turns the result, or the store's error, into the response feature 66
   lists for it.

### Who is asking

The service writes a type that reads the request and returns the depot to act
for, or a refusal. The generated code has no authentication of its own.

The traits `openapi-to-rust` generates pass a handler the path, `If-Match`,
and the body, and nothing about the caller. Its responses have no place for
an `ETag` either. The generated code wraps the router in a layer that does
both: it asks the service's type for the scope and makes it available to the
handler, and it adds the handler's `ETag` to the response. The service gets
the router already wrapped, so it cannot leave the layer off.

### Identifiers

A client may send the full IRI, the CURIE, or the part after the prefix, in
the URL and in the body. Responses always carry the full IRI. The URL's
identifier and the body's must agree.

### Overriding a handler

Each resource has a generated trait whose methods have default bodies. A
service that needs its own logic for one operation overrides that method and
keeps the rest. The override gets the same scope and unit of work, so it can
call the store and commit once.

### Operations the generator does not know

An operation described in the document's fragment gets a trait from
`openapi-to-rust` like any other. The service implements that trait itself.

A database error is a `500` whose body says nothing about its cause. The
cause goes to a hook that the service provides.

---

## Vertical Slices

### Slice 1: Read and write one resource

**Status:** Not Started

**User Value:** A service serves one kind of record over HTTP, and its author
writes only the wiring and who is asking.

**Acceptance Criteria:**
- [ ] `panschema generate` writes the file a `[generate.<name>.service]`
  section names, and `--check` covers it.
- [ ] A `service` section without an `operations` section is refused before
  any output is written.
- [ ] The generated service compiles beside the output of the
  `openapi-to-rust` version the docs name, and names no database driver.
- [ ] Each operation on a carrier returns the status and headers feature 66
  lists, through the router, including the `ETag`.
- [ ] A create that is repeated after its response was lost returns the
  stored record.
- [ ] An update with a stale `If-Match` returns `412` with the current record
  and its `ETag`, and changes nothing.
- [ ] A record that breaks one of the schema's rules gets `422` naming the
  rule, and nothing is written.
- [ ] A body that sets a server-assigned field gets `422`. One that leaves it
  out is accepted, even when the schema marks the slot `required`.
- [ ] The same record is found by its full IRI, its CURIE, and its local
  part, and every response carries the full IRI.
- [ ] A request the service's scope type refuses reaches no handler, and two
  requests at once never see each other's scope.
- [ ] A schema whose class has the same name as something the service
  generates either generates a file that compiles, or is refused before any
  output is written with a message naming the class.
- [ ] Every response the tests receive validates against the document.

**Notes:**
- The local part of an identifier needs a prefix to expand with. LinkML's
  `id_prefixes` on the class says which, and panschema does not model it yet.
- `openapi-to-rust` writes its own record types and has no setting for using
  others, so the handlers convert. If it gains one, the conversions go.
- Which errors `openapi-to-rust` answers before a handler runs is its choice.
  Feature 66's error table follows it: `400` for malformed JSON, `422` for a
  body of the wrong shape.

### Slice 2: Parts, and overriding a handler

**Status:** Not Started

**User Value:** Nested records are served too, and a service can replace one
operation without giving up the rest.

**Acceptance Criteria:**
- [ ] Each operation on a shipment, with its parcels, notes, and references,
  returns the status and headers feature 66 lists.
- [ ] A parcel can be listed, read, created, updated, and deleted beneath its
  shipment, and is `404` beneath any other.
- [ ] Creating a shipment with parcels in its body creates them all or none.
- [ ] An update to a shipment that carries parcels gets `422`, and changes
  nothing.
- [ ] A parcel can be changed without the shipment's `ETag`, and the
  shipment's `ETag` does not change.
- [ ] An operation the manifest leaves out is `405`.
- [ ] A service that overrides one method serves its own version of that
  operation and the generated version of the others.
- [ ] A service that implements an operation from the document's fragment
  serves it from the same router, under the same scope.

---

## Out of scope

- **Authentication and authorization.** The service decides who is asking;
  the database's policies decide what they see.
- **Rate limiting, CORS, tracing, and compression.** These are `tower`
  layers the service puts around the router.
- **Serving the document, or a page for browsing it.** The document is a file
  the service can embed and serve in one route.
- **Other frameworks.** Another one is another emitter over the same
  operations.

## Testing

- The router is tested in process, with no port, over an in-memory store
  written for the tests. A smaller set runs over the generated Postgres store
  in the job that has a real database.
- The output of the pinned `openapi-to-rust` is checked in as a fixture, so no
  test downloads it. Refreshing it is a deliberate step when the version
  moves.

---

## Slice Priority and Dependencies

| Slice | Priority | Depends On | Status |
|-------|----------|------------|--------|
| Slice 1 | Must Have | Feature 64 slice 1, feature 66 slice 1 | Not Started |
| Slice 2 | Must Have | Slice 1, feature 64 slice 2, feature 66 slices 2 and 3 | Not Started |

---

## Definition of Done

- [ ] All acceptance criteria are met and all slices are marked Completed
- [ ] All tests pass: `cargo nextest run`
- [ ] Library documentation is complete with examples: `cargo doc`
- [ ] No formatting errors or clippy warnings
- [ ] README.md, WHY.md, CHANGELOG.md, `docs/linkml-coverage.md`, and the
  shipped skill are updated
