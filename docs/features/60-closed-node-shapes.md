# Feature 60: Closed node shapes

**Feature:** The SHACL writer closes each class's node shape as LinkML's
`gen-shacl` does, and the RDF writers state a record the way LinkML's
`linkml-convert` does (its types and its slot values, and no `rdfs:label`),
so a record panschema writes passes the shapes panschema writes.

**User Story:** As a schema author who validates data with the generated
shapes, I want a record carrying a property its class does not declare
(a misspelled slot, a slot from another class) to fail validation, as it
fails `verify` and LinkML's validator, instead of passing unnoticed.

**Related:** [Feature 17](17-class-validation-constructs.md) (the shapes
writer), [Feature 59](59-classes-as-their-own-node-shapes.md) (each class
is its own node shape), [Feature 53](53-self-describing-datasets.md) (the
records' RDF).

**Approach:** Vertical Slicing with Outside-In TDD

---

## Why

An open node shape checks the properties it lists and nothing else, so a
record with an undeclared property conformed. `verify` and
`linkml-validate` reject that record, and so do the JSON Schema writer's
closed objects, so the shapes were the one projection that let it through.

`gen-shacl` writes `sh:closed true` on every concrete class and `false` on
an abstract class or a mixin, and lists in `sh:ignoredProperties`
`rdf:type` and the slots the class's subclasses add, so a subclass record
that a SHACL engine finds through `rdfs:subClassOf` still conforms to its
parent's shape (`conformance/probe_closed_shapes.py`, and
`conformance/probe_node_shapes.py` for the abstract and mixin cases).

`linkml-convert` writes a record as its `rdf:type` and its slot values,
and LinkML's data passes LinkML's closed shapes. panschema also wrote an
`rdfs:label` on each named record: a copy of its `name`, `label`, or
`title` slot, or its id capitalized when it had none. A closed shape
rejects that triple, and it states a name the data never gave. A schema
that wants `rdfs:label` on its records says so as LinkML does, with
`slot_uri: rdfs:label` on the slot.

---

## Vertical Slices

### Slice 1: Shapes closed as gen-shacl closes them, records written as LinkML writes them

**Status:** Complete

**User Value:** Validating data with the generated shapes rejects a
record with a property its class does not declare, and every record
panschema writes conforms.

**Acceptance Criteria:**
- [x] A concrete class's node shape is `sh:closed true`; an abstract
      class's and a mixin's are `sh:closed false`
      (`a_concrete_class_is_closed_and_an_abstract_class_or_mixin_is_not`).
- [x] Each node shape's `sh:ignoredProperties` lists `rdf:type` and the
      slots a subclass of the class carries that the class does not, a
      subclass being any class the OWL puts under it through
      `rdfs:subClassOf` at any depth: by `is_a`, `mixins`, or
      `subclass_of`, or by sharing a `class_uri` with a class that has
      such a parent (same test).
- [x] Classes sharing one `class_uri` share one shape with one `sh:closed`
      (true only when every one of them is concrete) and one
      `sh:ignoredProperties` (same test).
- [x] A record carries `rdf:type` and its slot values and no `rdfs:label`,
      whether or not its class has a `name`, `label`, or `title` slot
      (`a_record_states_its_types_and_slot_values_only`, and for a class
      with no such slot
      `a_record_breaks_a_closed_shape_only_with_an_undeclared_property`).
- [x] With panschema's data, OWL, and shapes loaded together, no record
      carries a property its class's closed shape rejects, including a
      subclass record checked against its parent's shape and against a
      concrete class it takes as a mixin, a record with no identifier,
      and a record whose class shares its IRI with a subclass of another
      (`a_record_breaks_a_closed_shape_only_with_an_undeclared_property`).
- [x] An instance graph's dataset description conforms when the schema
      has a class at `dcat:Dataset`, under that class's shape and its
      parent's (same test).
- [x] For an OWL/Turtle source, each individual keeps its `rdfs:label`
      and conforms to the shapes of its classes
      (`an_owl_sources_individuals_conform_to_its_closed_shapes`).
- [x] A slot mapped to a term of RDF, RDFS, OWL, or XSD, which is how a
      schema keeps `rdfs:label` on its records, is not declared as a
      property in the OWL output
      (`a_slot_at_a_reserved_vocabulary_term_is_not_redeclared`).
- [x] A record with a property its class does not declare is rejected by
      the same check (same test).
- [x] The CHANGELOG says that records no longer carry `rdfs:label` and
      that a schema maps its name slot to `rdfs:label` to keep one, and
      that the shapes now reject undeclared properties.

---

## Notes

- Two departures from `gen-shacl`'s output, both measured by
  `conformance/probe_closed_shapes.py`, where `gen-shacl` rejects LinkML's
  own data or writes an ill-formed shape. A concrete class used under
  another class's `mixins:` gets a closed shape that ignores only
  `rdf:type`, so the mixing class's record, which `gen-owl` makes its
  subclass, fails it; panschema ignores the mixing class's slots there as
  it does for an `is_a` parent. Two classes sharing a `class_uri` get two
  `sh:closed` values and two `sh:ignoredProperties` lists on one shape,
  where SHACL allows one of each; panschema writes one of each. The same
  rule gives a mixin's open shape the mixing classes' slots, where
  `gen-shacl` lists only `rdf:type`; an open shape ignores the list.

- Records keep `rdf:type owl:NamedIndividual`, which `linkml-convert`
  does not write. It declares an individual in OWL, the RDF output's
  vocabulary, and states nothing about the data, and a closed shape
  ignores every `rdf:type`.
- The schema docs and the graph keep a record's display label: they read
  it from the model, not from the RDF. Reading panschema's RDF back in
  through the OWL reader gives each record its id as its label, since the
  reader takes an individual's label from `rdfs:label`.
- Individuals an OWL source declares (read into schema annotations, the
  path issue #7 would replace) keep the `rdfs:label` their author wrote.
  They are not LinkML records, so the shape of each class such an
  individual is typed with, and of each class above it, ignores
  `rdfs:label`. The dataset description is handled the same way: the
  shape at `dcat:Dataset` and those above it ignore `dcterms:identifier`,
  `dcat:version`, and `dcterms:conformsTo`. Both are nodes panschema
  writes that no slot describes.
- There is no counterpart to `gen-shacl --non-closed`. Data of the
  user's own that hangs a property no slot declares on a node (an
  `rdfs:comment` on an OWL individual, say) fails the shapes, and the
  only way to accept it is to declare the slot.
- A shape cannot tell a record of its own class from a subclass's, so a
  parent's record carrying a slot only a subclass declares conforms.
  `verify` rejects it. `gen-shacl`'s shapes have the same limit.
- An open shape keeps its `sh:ignoredProperties` list, which a SHACL
  engine does not read while `sh:closed` is false, because `gen-shacl`
  writes one there too.
- `slot_uri: rdfs:label` made the OWL output declare `rdfs:label` an
  `owl:DatatypeProperty` with the class as its domain. A slot at a
  foreign term that is not reserved (`dcterms:title`, `schema:name`) is
  still declared on the vocabulary's own IRI, with a label and a range,
  and with the class as its domain when the slot is an attribute.
  `gen-owl` by default declares the slot at an IRI of the schema's
  instead, which LinkML's data and shapes never use, and with
  `--no-use-native-uris` declares the foreign IRI with a label, no
  domain, and a range only where the slot's is not a string. [Feature 61](61-foreign-slot-terms-in-owl.md) settles
  it for the OWL writer.
- The closedness check in the tests is SHACL's rule written in SPARQL (a
  predicate on a target node that is neither a property shape's
  `sh:path` nor in `sh:ignoredProperties`), the same query the probe runs
  against LinkML's own output, since no SHACL engine is a dependency.
