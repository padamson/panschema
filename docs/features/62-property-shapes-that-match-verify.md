# Feature 62: Property shapes that match `verify`

**Feature:** The SHACL property shapes reject three kinds of record that
`verify` and LinkML's validator reject and the shapes let through: two
values on a single-valued slot, a record that breaks a rule triggered by
an enum value, and a value outside a slot's `any_of` union.

**User Story:** As a schema author who validates data with the generated
shapes, I want the shapes to hold what `verify` holds for cardinality,
rules, and unions, so that a SHACL engine and `verify` give the same
verdict on the same record.

**Related:** [Feature 17](17-class-validation-constructs.md) (the shapes
writer and its rule shapes), [Feature 60](60-closed-node-shapes.md)
(closed node shapes; records that pass the shapes panschema writes).

**Approach:** Vertical Slicing with Outside-In TDD

---

## Why

`conformance/probe_property_shapes.py` puts one class through `gen-shacl`
and one record of it through `linkml-convert`. Against it, panschema's
property shapes fall short in three places.

- **Cardinality.** `gen-shacl` writes `sh:maxCount 1` on every
  single-valued slot, and on a multivalued one only its
  `maximum_cardinality`. panschema wrote `sh:maxCount` only for a
  declared `maximum_cardinality`, so a record with two values on a
  single-valued slot conformed.
- **A rule triggered by an enum value.** `gen-shacl` writes nothing for a
  rule; the conditional shape is panschema's own. Its precondition was
  `sh:hasValue "poor"`, a string, while a record states an enum value as
  the value's IRI. `sh:hasValue` compares terms, so the precondition never
  held and the rule never applied.
- **`any_of`.** `gen-shacl` writes `sh:or` over one member per branch:
  `sh:class` for a class, `sh:datatype` for a scalar, `sh:in` for an enum.
  panschema wrote a property shape with a path and nothing else, and
  reported no gap.

---

## Vertical Slices

### Slice 1: Single-valued slots and enum-triggered rules

**Status:** Complete

**User Value:** The shapes reject a record with two values where the
schema allows one, and a record that breaks a rule whose condition names
an enum value.

**Acceptance Criteria:**
- [x] A single-valued slot's property shape carries `sh:maxCount 1`,
      whatever its range, an identifier included
      (`cardinality_projects_to_min_and_max_count`).
- [x] A multivalued slot's property shape carries `sh:maxCount` only when
      the slot declares a `maximum_cardinality`, and then that number
      (same test).
- [x] A rule condition's property shape carries no `sh:maxCount` the
      condition does not state
      (`a_rule_projects_pre_and_post_condition_shapes`).
- [x] For an OWL/Turtle source no property shape is bounded to one value
      (`a_property_read_from_owl_is_not_bounded_to_one_value`).
- [x] A rule condition `equals_string` or `equals_number` on an
      enum-ranged slot is
      `sh:hasValue` the IRI a record states for that value, so the
      condition holds for a record carrying it (same test, and against a
      record
      `a_rule_triggered_by_an_enum_value_names_the_term_a_record_states`).
- [x] A rule condition `equals_string` naming a value the enum does not
      permit stays the string as written, which is what a record carrying
      that value states
      (`a_rule_condition_on_an_enum_slot_names_the_value_and_leaves_the_set_open`).
- [x] The CHANGELOG says a record with several values on a single-valued
      slot, or one breaking an enum-triggered rule, now fails the shapes.

### Slice 2: `any_of` unions

**Status:** Not Started

**User Value:** The shapes reject a value outside a slot's union, and a
record panschema writes for a union-ranged slot conforms.

**Acceptance Criteria:**
- [ ] A slot with an `any_of` gets `sh:or` on its property shape, one
      member per branch that names a range: `sh:class` for a class,
      `sh:datatype` for a scalar, `sh:in` over the value IRIs for an enum.
- [ ] A branch's `pattern` and value bounds ride on its member.
- [ ] A union-ranged slot keeps its cardinality on the property shape
      (`sh:maxCount 1` when single-valued), not on the members.
- [ ] A record's value under a union of scalars is written with the
      datatype of the first branch it fits, and a value one of the
      union's enums permits as that value's IRI, so the value satisfies
      the member written for that branch.
- [ ] The CHANGELOG says a value outside a slot's `any_of` now fails the
      shapes.

---

## Notes

- `gen-shacl` also writes `sh:nodeKind` (`sh:Literal` beside a datatype,
  `sh:IRI` beside a class). panschema writes neither. A blank-node record
  (a class with no identifier) is a valid value of a class-ranged slot in
  panschema's RDF, which `sh:nodeKind sh:IRI` would reject.
- `gen-shacl` lists an enum value with no `meaning` as a plain literal in
  `sh:in`, which is what `linkml-convert` writes for it. panschema states
  every enum value as an IRI in both places.
- `linkml-convert` writes a class reference under an `any_of` as a string
  literal, which fails the `sh:or` `gen-shacl` writes for the same slot.
  panschema writes the reference as an IRI.
- An OWL property holds any number of values unless it is an
  `owl:FunctionalProperty`. The OWL reader does not read that axiom, so
  every slot it builds reads as single-valued, and a bound implied from
  that would reject valid OWL data. Reading the axiom into `multivalued`
  is the reader's work and changes every output for an OWL source.
- A parent's shape applies to a subclass's records once the ontology is
  loaded with the data, so a subclass whose `slot_usage` loosens a slot
  (makes it multivalued, drops `required`, widens its range) has records
  that pass its own shape and fail the parent's. That holds for every
  constraint a property shape carries, and for `gen-shacl`'s shapes.
- Two permissible values with the same `meaning` are one IRI in a record,
  so a rule condition naming one holds for a record carrying the other,
  where `verify` compares the values as written.
- The checks in the tests ask for the shape triples and compare a
  record's terms with them. No SHACL engine is a dependency, so no test
  runs a validator over a passing and a failing record.
