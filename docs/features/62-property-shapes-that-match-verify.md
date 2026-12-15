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

**Status:** Complete

**User Value:** The shapes reject a value outside a slot's union, and a
record panschema writes for a union-ranged slot conforms.

**Acceptance Criteria:**
- [x] A slot with an `any_of` gets `sh:or` on its property shape, one
      member per branch, holding the branch's range, its `pattern` and
      value bounds, an `sh:or` for its own `any_of`, and only its facets
      when it names no range
      (`a_slot_any_of_is_an_sh_or_with_one_member_per_branch`).
- [x] A slot holds IRIs when its own range is a class or an enum, or,
      with no range of its own, when its branches name only classes or
      only enums. It is an object property, a class member is `sh:class`,
      and an enum member is `sh:in` over the value IRIs. Any other union
      holds literals and is a datatype property: an enum member is `sh:in`
      over the values' names, and a class is a member for a record inlined
      there (`sh:class`) and, where the class has an identifier, a member
      for the literal that cites one (the identifier's datatype)
      (`a_slot_any_of_is_an_sh_or_with_one_member_per_branch`,
      `a_union_slot_is_declared_stated_and_shaped_as_one_kind_of_value`).
- [x] A `range` beside a union (as a `slot_usage` leaves one, in either
      order) binds on the property shape as well, unless it is the
      schema's `default_range`, which LinkML leaves out beside a union. A
      member under a range that states a datatype keeps its facets and
      states none (`a_slot_any_of_is_an_sh_or_with_one_member_per_branch`).
- [x] A union with a member that asks nothing (a range with no datatype
      and no facets) is not written, since every value meets it
      (`a_slot_any_of_is_an_sh_or_with_one_member_per_branch`).
- [x] A union-ranged slot keeps its cardinality on the property shape
      (`sh:maxCount 1` when single-valued), not on the members
      (`a_slot_any_of_is_an_sh_or_with_one_member_per_branch`).
- [x] A record's value under a union is what the first range it meets
      makes of it: the slot's own range beside the union, then each branch
      whose facets the value meets, a branch's own `any_of` after it, and
      for a value that breaks every branch's facets the first range that
      types it. The value meets its property shape unless it breaks a
      facet, a record inlined at a union that holds literals is a node
      that meets its class member, and a rule condition on the slot names
      the term a record states, whatever range the condition names
      (`a_union_slot_is_declared_stated_and_shaped_as_one_kind_of_value`).
- [x] The OWL output declares the slot the kind of property its values
      are, with a union of enums ranging over the union of their classes,
      a datatype property ranging over a datatype alone, and no
      `rdfs:range` from a default range the union replaces
      (`a_union_slot_is_declared_stated_and_shaped_as_one_kind_of_value`).
- [x] A rule condition `equals_number` with a whole value names the
      integer a record states at a slot no range types
      (`a_union_slot_is_declared_stated_and_shaped_as_one_kind_of_value`,
      `a_whole_number_is_an_integer_as_far_as_a_float_holds_one_exactly`).
- [x] The CHANGELOG says a value outside a slot's `any_of` now fails the
      shapes.

### Slice 3: `verify` checks a union as LinkML does

**Status:** Complete

**User Value:** `verify` rejects the union values the shapes reject, so a
record that passes `verify` passes the shapes.

**Acceptance Criteria:**
- [x] A value at a slot with an `any_of` passes `verify` only when one
      branch accepts it: the branch's range, its `pattern` and bounds,
      and its own `any_of`. As LinkML's validator rules: `{integer, 1 to
      9} | {string, ^x}` takes `5` and `x1` and rejects `50` and `y1`;
      `{^a} | {^b}` rejects `c3`; `{{integer, to 9} | date} | boolean`
      takes `5`, a date, and `true` and rejects `50` and `4.5`; a class
      branch admits what the class's identifier admits, so `Crate |
      integer | Grade` takes `c9` and `good` and rejects `4.5` and `true`,
      and it is cited by a string whatever its identifier's own `any_of`
      says, so `Bin | boolean` takes `b1` and rejects `42`
      (`a_value_at_a_union_meets_verify_exactly_where_linkml_accepts_it`).
- [x] A `range` beside a union binds as well, unless it is the schema's
      `default_range`: an integer slot a `slot_usage` makes `boolean |
      string` rejects `4` and `abc`, a union a `slot_usage` narrows to
      `integer` rejects `abc`, and under `default_range: integer` a
      restated `integer` beside `boolean | string` takes `abc`. A class
      range there admits what its identifier admits: `Crate` beside
      `integer | string` takes `c1` and rejects `42`. The slot's own bound
      beside a union applies to a number and passes a string: `{to 100,
      integer | string}` takes `abc` and rejects `500` (same test).
- [x] A value at an enum is a string, at an enum-ranged slot as at an
      enum branch: `2` at an enum of `'1'` and `'2'` is the wrong kind and
      `'2'` passes, and `Level | {integer, from 10}` rejects `2` and takes
      `12` (same test).
- [x] A value whose kind a branch admits but whose facets or enum
      values no branch accepts is reported once, as
      `conformance/value-outside-union`, naming each branch it was
      checked against; one whose kind no branch admits is
      `conformance/scalar-kind-outside-range`, naming every range; and a
      branch `pattern` that does not compile is
      `conformance/invalid-pattern`, once however many places state it
      (`a_value_outside_a_union_is_reported_once_naming_the_branches_it_missed`).
- [x] The JSON Schema and OpenAPI projections take a union value where
      LinkML's validator does: the slot's range (unless it is the default
      range) and its facets bind beside its `anyOf`, and an optional slot
      still takes `null`
      (`a_union_slots_own_range_and_facets_bind_beside_its_branches`).
- [x] The CHANGELOG says `verify` now rejects a value outside a union's
      branches or beside it, and a number at an enum, and accepts a value
      a branch's own `any_of` admits; and that the JSON Schema keeps the
      slot's own range and facets beside its `anyOf`.

### Slice 4: references where the RDF declares an object property

**Status:** Not started

**User Value:** A record's reference at a union slot is written as the
record's IRI wherever the OWL declares the slot an object property, so
it meets the shape written for it.

**Acceptance Criteria:**
- [ ] The loader reads a string as a reference where the slot's binding
      range is a class, or where it has none and the slot's branches name
      only classes, with a `default_range` beside a union left out.
- [ ] `verify` rejects a reference whose target's class the binding range
      does not admit, as it does one outside the union.
- [ ] Records at both kinds of slot meet their property shapes.

---

## Notes

- `gen-shacl` also writes `sh:nodeKind` (`sh:Literal` beside a datatype,
  `sh:IRI` beside a class). panschema writes neither. A blank-node record
  (a class with no identifier) is a valid value of a class-ranged slot in
  panschema's RDF, which `sh:nodeKind sh:IRI` would reject.
- `gen-shacl` lists an enum value with no `meaning` as a plain literal in
  `sh:in`, which is what `linkml-convert` writes for it. panschema states
  every enum value as an IRI in both places, except under a union that
  holds literals, where it is the value's name in both.
- `gen-shacl` drops a branch's `pattern` and value bounds: its members
  carry only the branch's range, and a branch with only facets is an
  empty member any value meets. LinkML's validator applies them per
  branch (the probe has it reject `50` at `{range: integer,
  maximum_value: 9}` or `{range: string, pattern: "^x"}`), so panschema
  keeps them on the member, and `verify` checks them.
- LinkML keeps both a `range` and an `any_of` on a slot whose
  `slot_usage` adds one over the other, and its validator checks both,
  leaving out a range equal to the `default_range`. `gen-shacl` writes
  only the union. `verify` checks both, as LinkML's validator does.
- The reference gives no reading of a union that mixes kinds. `gen-owl`
  declares every union slot an `owl:ObjectProperty` with no range, a
  union of scalars included, and `linkml-convert` writes a value under a
  union as authored, so a class reference is a string literal, which
  fails the `sh:class` member `gen-shacl` writes for the same slot. OWL 2
  DL makes a property an object property or a datatype
  property, so panschema lets the slot's ranges decide and writes the
  declaration, the values, and the shapes to match: IRIs when the slot's
  own range is a class or an enum, or its branches name only classes or
  only enums, and literals otherwise.
- A record inlined at a union that holds literals (a mapping where a
  class branch sits beside a scalar one) is still a node, so that slot's
  datatype property holds a node, which OWL 2 DL does not allow. The
  shapes take it: the class is a member of its own beside the literal
  that cites a record.
- The loader reads a slot's values under the nearest declaration's
  ranges: its `any_of` branches, or else its `range`, and not a branch's
  own `any_of`. The OWL declaration and the shapes follow it for a nested
  union, by letting only the branches that name a range decide what the
  slot holds. Two cases still disagree, both where the loader departs
  from LinkML: a class range with a union beside it that names a scalar,
  and a union of classes under a `slot_usage` that restates the default
  range. The loader keeps a string there as a literal, and the shapes ask
  for a reference.
- A property is declared once, from the slot's own definition. A class
  whose `slot_usage` changes what the slot holds (a string slot made a
  class reference) writes records the declaration does not describe, as
  it did before unions were read.
- A slot's range and a branch's can be different datatypes that share
  values (`float` and `integer` both admit `5`), and a literal has one
  datatype. The property shape states the slot's and the member states
  none, so the shapes take `5.5` there, where LinkML's validator
  rejects it. A member left with nothing to state (an `integer` branch
  with no facets under a `float` slot) is one every value meets, so that
  union is not written and its other members' facets go with it.
- A rule condition's `sh:hasValue` is one term. At a slot no range types
  (a custom type, or no range and no default), a record states a number
  as it was authored, and a whole `equals_number` names the integer, so
  a record that spells the value `5.0` does not meet the condition.
- A branch whose range is a custom type (`types:`) has no datatype, as a
  slot ranged on a custom type has none, so a union holding one with no
  facets is not written.
- A string at a union of a class and a scalar loads as a literal, and
  is written as one, typed as the class's identifier is.
  `verify` does not check that it names a record.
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
- The RDF writer and `verify` each walk a slot's `any_of`. For a branch
  with both a range and its own `any_of`, `verify` asks that the value
  meet both, and the writer may type a value under the branch's range
  alone, so a record can be written under a branch `verify` rejects.
  Building the writer's typing on `verify`'s reading of the union would
  leave one walk.
- `verify` checks a value's kind against a `date`, `datetime`, or
  `time` range, not its lexical form, at a union branch as at any slot.
  LinkML's validator rejects `abc` at a date, the RDF writes it as a
  plain string, and the shapes reject that, so `verify` passes a value
  the shapes reject there.
- The checks in the tests ask for the shape triples and compare a
  record's terms with them. No SHACL engine is a dependency, so no test
  runs a validator over a passing and a failing record.
