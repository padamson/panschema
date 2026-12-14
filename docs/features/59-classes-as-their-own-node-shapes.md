# Feature 59: Classes as their own node shapes

**Feature:** The SHACL writer names each class's node shape with the
class's own IRI, as LinkML's `gen-shacl` does, instead of minting
`{class IRI}Shape` beside it.

**User Story:** As a schema author whose class reuses a term from another
vocabulary (`class_uri: schema:Person`), I want the generated shapes to
mint no IRI in that vocabulary, so the shapes file never claims
`schema:PersonShape` exists.

**Related:** [Feature 17](17-class-validation-constructs.md) (the shapes
writer), [Feature 58](58-structural-nodes-as-blank-nodes.md) (the
structural nodes under each shape, which already have no IRI).

**Approach:** Vertical Slicing with Outside-In TDD

---

## Why

The writer named each node shape `{class IRI}Shape`. For a class in the
schema's own namespace, that put an IRI in the namespace that no
documentation page describes, the same cost feature 58 removed for list
cells and property shapes. For a class whose `class_uri` lies in another
vocabulary, it minted an IRI in a namespace the schema does not own.

`gen-shacl` names the node shape with the class IRI, for a concrete,
abstract, mixin, or inheriting class, and for one whose `class_uri` is in
another vocabulary, and also targets that IRI with `sh:targetClass`
(`conformance/probe_node_shapes.py`). A shape that is also its class is
the pattern SHACL itself names (an implicit class target, SHACL §2.1.3.3),
and it is how a person writing shapes by hand for a schema's own classes
usually spells them.

---

## Vertical Slices

### Slice 1: A class's node shape is the class IRI

**Status:** Complete

**User Value:** Generated shapes mint no IRI of their own, so a class
taken from another vocabulary leaves that vocabulary's namespace alone,
and a shape is found by the class it constrains.

**Acceptance Criteria:**
- [x] Each class's node shape is the class's IRI (its `class_uri` when it
      has one), typed `sh:NodeShape`, with `sh:targetClass` the same IRI,
      for a concrete, abstract, mixin, and inheriting class
      (`a_class_is_its_own_node_shape`).
- [x] A class whose `class_uri` lies in another vocabulary gets its shape
      at that IRI, and the shapes name no other IRI in that vocabulary
      (`a_class_from_another_vocabulary_mints_nothing_there`).
- [x] The property shapes and rule shapes hang from the class IRI with the
      constraints they carried before (the existing property-shape and
      rule tests, which query from the class IRI).
- [x] The SHACL output's IRIs in the schema's namespace are the schema's
      own classes and slots (and the enum values its `sh:in` lists name),
      with no `…Shape` IRI
      (`only_the_schemas_own_terms_are_named_in_its_namespace`).
- [x] The CHANGELOG says that shapes graphs which referred to a node shape
      by its `…Shape` IRI now find it at the class IRI.

---

## Notes

- `sh:targetClass` stays, though an implicit class target would make it
  redundant in a graph that also types the class `rdfs:Class`. The
  shapes file alone carries no such typing, and `gen-shacl` writes the
  target explicitly.
- `gen-shacl` also writes `sh:closed` (true on a concrete class, false on
  an abstract class or a mixin) and `sh:ignoredProperties`.
  [Feature 60](60-closed-node-shapes.md) writes them.
- The blank-node labels under each shape change, since a label digests
  its owner's IRI (feature 58). They are stable from run to run as before.
