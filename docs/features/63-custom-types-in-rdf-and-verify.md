# Feature 63: Custom types in RDF and `verify`

**Feature:** A slot ranged on a custom type (a `types:` entry) holds what
the type says, in `verify`, the SHACL shapes, the records' RDF, and the
OWL: the type's datatype, its `pattern`, and its value bounds.

**User Story:** As a schema author who declares `Zip: {typeof: string,
pattern: '^[0-9]{5}$'}` and ranges slots on it, I want `verify`, a SHACL
engine, and an OWL reasoner to reject `zip: abc` as LinkML's validator
does, so that the type means the same thing in every output.

**Related:** [Feature 62](62-property-shapes-that-match-verify.md)
(property shapes that match `verify`), [Feature 32](32-json-schema-writer.md)
(the JSON Schema writer, the one output that reads a type's `pattern`
today).

**Approach:** Vertical Slicing with Outside-In TDD

---

## Why

`conformance/probe_custom_types.py` declares a type with a `pattern`,
types built on it with and without a pattern of their own, a type with an
XSD `uri` of its own, a type with value bounds and one built on it with a
wider bound, and a type with a `uri` outside XSD, and ranges a slot on
each. LinkML reads them this way:

- **Datatype.** A value's kind is the base primitive of the type's
  `typeof` chain, and its datatype is the nearest `uri` on the chain.
  `gen-shacl` writes `sh:datatype xsd:string` for `Zip`,
  `xsd:nonNegativeInteger` for a type whose `uri` is that, and `ex:Code`
  for a type whose `uri` is `ex:Code`; `linkml-convert` types each value's
  literal the same way. The validator reads none of it: a type's `uri`
  never decides whether a value is valid.
- **Facets.** `pattern`, `minimum_value`, and `maximum_value` each come
  from the nearest declaration that states them: the slot, then each type
  up the `typeof` chain. A type built on `Zip` with `pattern: '^9'` takes
  `9abc` and rejects `12345`; a slot ranged on `Zip` with `pattern: '^1'`
  takes `1abc`. A type built on `Small` (1 to 10) with `maximum_value: 20`
  takes `15` and still rejects `0`. A pattern binds text alone: `80` is
  valid under an integer type with `pattern: '^[0-9]{4}$'`. A union
  branch that names a type takes the type's pattern, whether or not the
  type is the schema's default range.
- **Base.** A root type declared with `uri` and `base` and no `typeof`
  is checked by its `base`: `5` is rejected under `RootCode: {uri:
  ex:RootCode, base: str}`.
- **OWL.** `gen-owl` by default writes each type as an `owl:Class` and
  every slot as an `owl:ObjectProperty` with no range. With types as
  literals (`--no-type-objects`), it declares each type an
  `rdfs:Datatype` restricting its base datatype by its facets, and ranges
  a slot on it in a class restriction.

panschema reads none of this outside the JSON Schema writer. A slot
ranged on `Zip` gets no `sh:datatype`, no `sh:pattern`, and no
`rdfs:range`; a record's value is a plain or `xsd:integer` literal
whatever the type's `uri`; `verify` takes `zip: abc`; and a type's
`minimum_value` and `maximum_value` are dropped at load without a
warning.

---

## Vertical Slices

### Slice 1: A type's datatype and pattern

**Status:** Complete

**User Value:** `verify` and the shapes reject a value that breaks the
pattern of the type its slot is ranged on, and a record's value is a
literal of the XSD datatype the type states.

**Acceptance Criteria:**
- [x] `verify` checks a text value at a slot ranged on a custom type
      against the nearest pattern: the slot's own, else the nearest type
      on the `typeof` chain that states one. `zip: abc` is rejected,
      `local: 9abc` taken and `local: 12345` rejected, `ones: 1abc`
      taken, and `port: 80` taken under an integer type with a pattern. A
      union branch ranged on a type reads it alike, whether or not the
      type is the default range (`nested: 9abc` is rejected). A finding
      about a type's pattern names the type
      (`a_custom_type_s_pattern_binds_unless_a_nearer_one_replaces_it`,
      `invalid_pattern_in_the_schema_is_reported_not_panicked`).
- [x] The slot's property shape states the type's datatype: the nearest
      `uri` on the chain that names an XSD datatype panschema can check a
      value against (`xsd:nonNegativeInteger` at `tally`, and at `count`,
      whose type is built on `Tally` with a `uri` outside XSD), else its
      base primitive's XSD datatype (`xsd:string` at `zip` and at `code`,
      `xsd:double` at `ratio`). It states that same nearest pattern, one
      `sh:pattern` (`^1` alone at `ones`), and only where the values are
      text (none at `port`). A bound the shape states can be ordered
      against a record's value (`ratio`)
      (`a_custom_typed_slot_is_shaped_as_its_type`).
- [x] A record's value at the slot is a literal of that datatype:
      `"5"^^xsd:nonNegativeInteger` at `tally`, `"0.5"^^xsd:double` at
      `ratio`, and a plain string at `zip` and at `code`. A value the
      stated datatype cannot hold stays as authored: `-1` at `tally` is
      an `xsd:integer`, and `tomorrow` under a string type whose `uri` is
      `xsd:dateTime` a plain string. A union branch ranged on a type is
      tried before the branches nested under it, so a date at a branch
      ranged on a string type is a string
      (`a_custom_typed_value_is_a_literal_of_its_type_s_xsd_datatype`,
      `a_literal_of_a_stated_datatype_is_one_the_datatype_holds`).
- [x] The JSON Schema writer reads a type through the same model
      functions, and writes what it wrote before, except that a root
      type whose `uri` is an XSD integer type its own table missed
      (`xsd:byte`, `xsd:unsignedShort`, `xsd:unsignedByte`) is now an
      integer, and one whose `uri` miscases an XSD name (`xsd:datetime`)
      is now a plain string, as XSD names are case-sensitive
      (`a_root_type_s_uri_maps_to_its_json_type`).
- [x] The CHANGELOG says what a custom-typed slot now holds in `verify`,
      the shapes, and the records' RDF.

### Slice 2: A type's value bounds

**Status:** Complete

**User Value:** A type's `minimum_value` and `maximum_value` bind every
slot ranged on it, and a key panschema does not model on a type is
reported, not dropped.

**Acceptance Criteria:**
- [x] A type's `minimum_value` and `maximum_value` load, and `verify`
      checks each at every slot ranged on the type, taking the nearest
      bound stated: `small: 0` and `small: 11` are rejected, `wider: 15`
      taken and `wider: 0` rejected, and `raised: 15` taken. A union
      branch ranged on the type takes its bounds too (`either: 11`
      rejected), and a violation names the type whose bound it breaks
      (`a_custom_type_s_bounds_bind_unless_a_nearer_one_replaces_them`).
- [x] The property shape states them as `sh:minInclusive` and
      `sh:maxInclusive`, at the slot's shape or at the member of its
      `sh:or` naming the type
      (`a_custom_type_s_bounds_are_stated_unless_a_nearer_one_replaces_them`).
      A union value is a literal of the first branch whose type's bounds
      it meets, so it conforms to that `sh:or`
      (`a_custom_typed_value_is_a_literal_of_its_type_s_xsd_datatype`).
      The JSON Schema writer states them as `minimum` and `maximum`, taking the
      values LinkML's validator takes
      (`a_custom_type_s_bounds_bind_unless_a_nearer_one_replaces_them`).
- [x] A key on a type that panschema parses but does not model is
      reported as one is on a class, and fails `--strict`. A type's
      mappings are modeled, as a class's are, so they draw no warning
      (`a_type_s_unmodeled_key_is_reported_and_its_bounds_and_mappings_are_not`).
- [x] The type's card states its bounds and lists its mappings
      (`html_writer_renders_enum_and_type_sections`).
- [x] The CHANGELOG says a type's bounds now bind.

### Slice 3: A root type's `base`

**Status:** Not Started

**User Value:** A root type declared the way LinkML's own types are, with
a `uri` and a `base` and no `typeof`, is checked and written by its base,
whatever its `uri` names.

**Acceptance Criteria:**
- [ ] A type's `base` loads, and a type with no `typeof` reaches the
      primitive its `base` names (`str` a string, `int` an integer, and
      so on), as LinkML's validator reads it: `root: 5` is rejected at
      `RootCode: {uri: ex:RootCode, base: str}`. A probe settles which
      binds where a root type's `base` and an XSD `uri` name different
      primitives.
- [ ] The slot's shape and a record's literal take that primitive's XSD
      datatype, and the JSON Schema, Rust, and Postgres writers its type.
- [ ] The CHANGELOG says a root type's `base` now decides its primitive.

### Slice 4: Custom types as OWL datatypes

**Status:** Not Started

**User Value:** The OWL states what a custom-typed slot holds, so a
reasoner or a reader of the ontology sees the type, and panschema reads
its own OWL back with the type intact.

**Acceptance Criteria:**
- [ ] Each custom type is an `rdfs:Datatype` at its IRI (its `uri` where
      that is not an XSD datatype, else its name in the default prefix),
      equivalent to its base XSD datatype restricted by its facets as
      `verify` reads them: `Zip` by `xsd:pattern "^[0-9]{5}$"`,
      `LocalZip` by `^9` alone, `Wider` by `xsd:minInclusive 1` and
      `xsd:maxInclusive 20`, and a type with no facets equivalent to its
      datatype.
- [ ] A slot ranged on a custom type is an `owl:DatatypeProperty` whose
      `rdfs:range` is the type's IRI.
- [ ] The OWL reader reads such a declaration back as a type with its
      base and facets, and a slot ranged on it keeps that range.
- [ ] The CHANGELOG says how a custom type is declared in the OWL.

---

## Notes

- **A `uri` outside XSD does not type a literal.** `linkml-convert`
  writes `"0.5"^^ex:Quotient`, and `gen-shacl` writes `sh:datatype
  ex:Quotient` beside the slot's `sh:minInclusive`. SPARQL orders and
  compares only the datatypes it knows, so an engine that follows the
  SHACL specification rejects every such record against LinkML's own
  shapes, a query cannot compare the values, and OWL 2 DL does not allow
  the literal. panschema keeps the base primitive's XSD datatype there,
  in the record and in the shape (`0.5` an `xsd:double`, `c-1` a plain
  string). The type's IRI names its OWL datatype (slice 4).
- An XSD datatype panschema has no check for (`xsd:gYear`,
  `xsd:hexBinary`) is passed over the same way, and so is a `uri` that a
  miscased name or an unknown prefix keeps from naming one. panschema
  reports nothing about such a `uri`.
- The validator does not check a value against a type's `uri`: `-1` is
  valid under `xsd:nonNegativeInteger`, and `tomorrow` under a string
  type whose `uri` is `xsd:dateTime`. `linkml-convert` writes both as
  literals of the stated datatype, which are ill-typed. panschema keeps
  such a value as authored, so no ill-typed literal is written, and the
  shape's `sh:datatype` rejects the record where `verify` does not.
- LinkML's validator and `gen-shacl` disagree on a slot pattern beside a
  type's. `gen-shacl` writes both as `sh:pattern`; the validator applies
  the slot's alone, so `1abc` is valid at `ones`. panschema follows the
  validator in every output.
- They disagree on a pattern over values that are not text as well.
  `gen-shacl` writes an integer type's pattern as `sh:pattern`, which
  tests the literal's lexical form and rejects `80`; the validator
  applies a pattern to a string alone. panschema states `sh:pattern`
  only of text. A slot's own pattern beside a union with a numeric
  branch is still stated of every value.
- The range a union branch names binds whether or not it is the schema's
  default range: the validator rejects `9abc` at a branch naming the
  default type. Only at the slot itself is a default range beside a
  union left out.
- A root type with no `typeof` whose `uri` names no XSD datatype
  panschema reads reaches no primitive until its `base` is read (slice
  3): `verify` does not check a value's kind there, and no shape or
  literal states a datatype.
- `gen-owl` with types as literals declares a derived type as the
  intersection of its base type and its own facets, so its OWL rejects
  what the validator takes (`9abc` at `LocalZip`). panschema restricts
  the base datatype by the facets `verify` reads.
- `gen-owl` ranges a typed slot in a class restriction
  (`owl:allValuesFrom`) and gives the property no `rdfs:range`. panschema
  writes `rdfs:range`, as it does for every other slot.
- A `uri` may name a term that is already a class (a unit ontology's
  `ratio`). OWL 2 DL does not let one IRI be a class and a datatype, so
  slice 4 has to decide what such a type's datatype IRI is.
- A branch naming the default range beside a union of its own binds no
  kind, as at a slot, while its type's facets still bind: the probe
  takes the number `12345` at such a branch naming the string type
  `Zip`. `verify` and the shapes bound the kind there and now read the
  branch's range as JSON Schema already did
  (`a_custom_type_s_pattern_binds_unless_a_nearer_one_replaces_it`,
  `a_custom_typed_slot_is_shaped_as_its_type`).
- A union value takes the first branch whose facets it meets, its type's
  bounds included, as feature 62 types a value by a branch's own bounds:
  `11` under `{any_of: [{range: Small}, {range: decimal}]}` is an
  `xsd:decimal`, where `linkml-convert` writes an `xsd:integer` that the
  shape's `sh:or` rejects.
- A bound is read as a number, on a type as on a slot, so a schema that
  bounds a type or a slot with a date (`minimum_value: '2020-01-01'`)
  does not load. LinkML allows any value there; reading a non-numeric
  bound is its own construct.
- Not in this feature: the Postgres writer still writes a custom-typed
  column as its base type with no `CHECK` for the type's pattern or
  bounds, and the Rust writer still writes the base type.
