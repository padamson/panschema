# Feature 58: Structural nodes as blank nodes

**Feature:** The OWL and SHACL writers give the nodes that only hold a
construct together (list cells, a union's class expression, property
shapes, the shapes a rule is built from) no IRI, as LinkML's `gen-owl` and
`gen-shacl` do. The schema's namespace then holds only the schema's own
terms, and the Turtle, RDF/XML, and N-Triples output still repeats byte
for byte.

**User Story:** As a schema author who registers my schema's namespace, I
want the generated OWL and SHACL to mint IRIs only for the terms I
defined, so the namespace's redirect never has to answer for
`Status/valuecell0` or `ShelfShape/rule0/notpre`.

**Related:** [Feature 17](17-class-validation-constructs.md) (the rule
shapes), [Feature 27](27-rdf-owl-family-output-verification.md) (the RDF
family's oracle), [Feature 53](53-self-describing-datasets.md) (the
blank-node labels that keep concatenated datasets apart).

**Approach:** Vertical Slicing with Outside-In TDD

---

## Why

Both writers named every structural node under the subject it hangs
from (`{enum}/valuecell{j}`, `{slot}/range`, `{shape}/{slot}`,
`{shape}/rule{i}/pre`), so the output was stable and a consumer could
query into a list. The cost is that each of those IRIs sits in the
schema's namespace, and a registered namespace claims its IRIs resolve.
No documentation page describes a list cell.

LinkML's generators write the lists, the union's range, and the property
shapes as blank nodes (`conformance/probe_structural_nodes.py`), and keep
the output stable by labeling the blank nodes with RDF Dataset
Canonicalization (RDFC-1.0). `gen-shacl` writes no shapes for rules, so
panschema's rule shapes follow the same convention without a LinkML
counterpart. The same choice suits a person writing OWL or SHACL by
hand, who writes a list as `( … )` and a property shape as `[ … ]`.

---

## Vertical Slices

### Slice 1: OWL and SHACL write structural nodes as blank nodes

**Status:** Complete

**User Value:** Generated OWL and SHACL put only the schema's own terms in
its namespace, so the namespace can be registered without redirect rules
for generated structure.

**Acceptance Criteria:**
- [x] The OWL output (Turtle, JSON-LD, RDF/XML, N-Triples) writes an
      enum's `owl:oneOf` list cells, and a class union range with its
      `owl:unionOf` list cells, as blank nodes. Every IRI it writes in the
      schema's namespace is a class, slot, enum, permissible value, or
      individual the schema or its data names
      (`only_the_schemas_own_terms_are_named_in_its_namespace`).
- [x] The SHACL output writes property shapes, `sh:in` and `sh:or` list
      cells, `sh:or` member shapes, and every shape a rule is built from
      (the precondition, the postcondition, the `sh:not` wrapper, and their
      property shapes and `any_of` alternatives) as blank nodes. Node shapes
      keep their IRIs (same test).
- [x] Each output still states what it stated before: the same lists in
      the same order, and the same constraints on each shape, reached from
      the node shape or the property they belong to
      (`lists_and_shapes_are_reached_from_their_owner_in_order`).
- [x] Generating twice gives byte-identical Turtle, RDF/XML, and
      N-Triples, and so does a schema whose rules are declared in another
      order (`structural_blank_nodes_repeat_byte_for_byte`). The model
      already keeps classes, slots, and enum values in name order. JSON-LD writes the
      same graph each time, but sophia's JSON-LD serializer orders a
      node's keys differently from run to run, so its bytes vary as they
      did before.
- [x] Concatenated N-Triples of two outputs keep their structural nodes
      apart unless the two schemas' structure is identical, in which case
      the shared triples are the same triples
      (`concatenated_schemas_keep_their_structural_nodes_apart`).
- [x] An edit elsewhere in the schema, such as its version, moves no
      blank-node label (`an_unrelated_edit_moves_no_blank_node_label`).
- [x] A schema with a long enum used by two classes writes its shapes;
      labeling takes time in proportion to the graph's size and no deep
      stack (`a_long_enum_on_two_classes_writes_its_shapes`).

**Notes:**
- A blank node's label is a digest of its parent (an IRI, or the
  parent's own label), the predicate it hangs from, and everything below
  it (`_:node-1a2b…`). Every structural node hangs from exactly one
  parent, so the blank nodes form trees rooted at IRIs and the labels
  take one pass up and one pass down.
- The labels are not LinkML's. RDFC-1.0, which LinkML uses, overflowed
  the stack on an enum of a few thousand values shared by two classes,
  in both sophia's and oxrdf's implementations, and its time grows with
  the square of the list. Its labels also restart at `c14n0` in every
  document, so two schemas' nodes would merge when N-Triples are
  concatenated, and they all move on any edit to the schema. A blank
  node's label is local to its document, so the label carries no
  meaning LinkML decides; where the nodes are blank is what matches.
- Only the schema's own graph is labeled this way. Records and the
  dataset node keep the labels [Feature 53](53-self-describing-datasets.md)
  gives them.
- Out of scope: naming node shapes by the class IRI, as `gen-shacl` does
  (`ex:Shelf`, where panschema wrote `ex:ShelfShape`).
  [Feature 59](59-classes-as-their-own-node-shapes.md) does this.
- Found while testing, and out of scope here:
  - A slot whose range is an `any_of` (`size: {any_of: [{range:
    integer}, {range: float}]}`) gets no `sh:or` in SHACL, where
    `gen-shacl` writes `sh:or ( [ sh:datatype xsd:integer ] [ sh:datatype
    xsd:float ] )`. An `any_of` of classes gets neither `sh:or` nor
    `sh:class`, and an `any_of` of types gets no OWL range. A rule
    condition's `any_of` does get its `sh:or`.
  - An enum's permissible values are written in alphabetical order, where
    LinkML keeps the order the schema declares them in.

---

## Slice Priority and Dependencies

| Slice | Priority | Depends On | Status |
|-------|----------|------------|--------|
| Slice 1 | Must Have | None | Complete |

---

## Definition of Done

- [x] All acceptance criteria met
- [x] All tests passing: `cargo nextest run`
- [x] `cargo doc`, `cargo fmt --check`, and clippy clean
- [x] CHANGELOG.md updated
