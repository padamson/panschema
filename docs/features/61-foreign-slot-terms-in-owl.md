# Feature 61: Foreign slot terms in OWL

**Feature:** A slot whose `slot_uri` is a term from another vocabulary
(`dcterms:title`, `schema:name`) is declared in the OWL by its property
type alone. The OWL states no domain, range, label, or comment of a term
the schema does not mint, so loading it beside that vocabulary's own
ontology adds nothing to the vocabulary.

**User Story:** As a schema author who maps `title` to `dcterms:title`, I
want panschema's OWL to use the same IRI as my records and shapes without
asserting that every `dcterms:title` in the world has my class as its
domain, so that a reasoner run over my ontology and anyone else's data
using Dublin Core draws no conclusion I did not mean.

**Related:** [Feature 60](60-closed-node-shapes.md) (which stopped the OWL
redeclaring RDF, RDFS, OWL, and XSD terms),
[Feature 63](63-custom-types-in-rdf-and-verify.md) (which records a type's
own IRI through imports as its `definition_uri`).

**Approach:** Vertical Slicing with Outside-In TDD

---

## Why

`conformance/probe_foreign_slot_uris.py` declares, in a main schema and in
a library it imports, a native slot, a slot mapped to a `dcterms:` term,
and a slot renamed inside the schema's own namespace (`slot_uri:
main:labelText`), plus an attribute mapped to `schema:name`. LinkML reads
them this way:

- **Every slot has a native IRI in the schema that defines it.**
  `SchemaView.get_uri(native=True)` gives `main:title` for main's `title`
  and `lib:count` and `lib:creator` for the library's slots, whatever their
  `slot_uri`. An imported slot keeps its own file's namespace.
- **The records and the shapes use the `slot_uri`.** `linkml-convert`
  writes `dcterms:title`, `schema:name`, and `lib:tallyOf` as predicates,
  and `gen-shacl` uses the same IRIs as `sh:path`.
- **`gen-owl` declares one or the other, and never a domain.** By default
  it declares each slot at its native IRI with a label, so its
  ontology describes `main:title`, a property the records never use, and
  says nothing of `dcterms:title`. With `--no-use-native-uris` it declares
  the `slot_uri` instead, foreign terms included, with a label and, for
  a range other than a string, a range (`dcterms:extent` ranges on
  `linkml:Integer`).

panschema declares each slot at its `slot_uri`, which keeps the OWL, the
records, and the shapes on one IRI. It also gives the term a label, a
range, a comment, and, when the slot is an attribute, the class as its
`rdfs:domain`. On `dcterms:title` those are claims about Dublin Core:
under RDFS inference every resource anywhere with a `dcterms:title`
becomes an instance of the schema's class.

A term the schema mints is its own to describe; a term it borrows is not.
A slot is **foreign** when its `slot_uri` lies outside the namespace of
the schema that defines it. That schema is the one whose native IRI the
slot has, so a library's slot is judged against the library's namespace
even after it is imported. A rename inside the schema's own namespace
(`main:labelText`) is not foreign.

## Vertical Slices

### Slice 1: A foreign slot is declared by its type

**Status:** Complete

**User Value:** The OWL keeps the IRI the records and shapes use for a
slot mapped to another vocabulary's term, and asserts nothing about that
term but that it is a property.

**Acceptance Criteria:**

- [x] A slot whose `slot_uri` lies outside its defining schema's namespace
  is declared as an `owl:ObjectProperty` or `owl:DatatypeProperty`, by the
  same rule as any slot, with no `rdfs:domain`, `rdfs:range`,
  `rdfs:label`, or `rdfs:comment`. This holds for a top-level slot and an
  attribute.
- [x] A slot at its native IRI, and one whose `slot_uri` renames it inside
  its defining schema's namespace, are declared as today.
- [x] A schema's namespace is its default prefix's expansion as written.
  A schema with none owns the terms under its `id` followed by `/`, where
  LinkML mints them, or by `#`, where panschema does; an `id` that
  already ends in either is the namespace itself.
- [x] A slot imported from a schema with another namespace is judged
  against that schema's namespace: a native or renamed library slot is
  declared as today, and a library slot mapped to `dcterms:creator` is
  declared by its type. The loader records the slot's native IRI as its
  `definition_uri`, LinkML's metaslot for it, which the merged schema
  (`linkml_schema`) carries too.
- [x] The OWL reader records a property's IRI as its `definition_uri`
  when it lies in the ontology's own namespace, so an ontology's own
  properties, read alone or imported, stay its own, and one at another
  vocabulary's term (`dcterms:title`) is still borrowed.
- [x] A `slot_uri` whose prefix the schema does not declare is not judged
  foreign: the slot is declared as before, at the CURIE as written.
- [x] A slot that states `definition_uri` itself is judged against that
  IRI's namespace: the IRI less the slot's name where it ends in it, else
  the IRI up to its last `/` or `#`. A `definition_uri` whose prefix the
  schema does not declare is reported, and the slot is judged against
  its schema's namespace.
- [x] Two files that declare one slot alike, apart from the native IRI
  each pins, declare one slot and report no collision.
- [x] The records' RDF, the SHACL shapes, the HTML, and the graph still
  name the slot by its `slot_uri`.
- [x] A foreign slot that states a `domain`, `is_a`, `inverse`, a relationship
  characteristic (`symmetric`, `transitive`, and the rest), `deprecated`,
  or a mapping has it left out of the OWL, and each OWL and RDF writer
  reports it, naming the slot, the term, and what was left out.
- [x] A slot at an RDF, RDFS, OWL, or XSD term is still not declared at
  all, and what it states of those kinds is reported the same way.

## Notes

- The OWL now says nothing that ties a foreign term to the classes using
  it. `gen-owl` ties them with class restrictions, which panschema's OWL
  writer does not write for any slot yet; until it does, the shapes carry
  which class takes the term and with what range.
- `gen-owl --no-use-native-uris` gives a foreign term a label, and a
  range where the slot's is not a string. panschema leaves both off: a
  range on `dcterms:extent` is a claim about every use of the term, and a
  label in the schema's words would sit beside the vocabulary's own.
- The comparison is by IRI prefix: `https://example.org/mainframe/x` is
  outside `https://example.org/main/`. Stripping the slot's name from its
  `definition_uri` keeps a namespace that ends in neither `/` nor `#`
  (`ex_`, or OBO's `RO_`) intact for an imported slot too.
- A schema with no default prefix mints its elements under `{id}#`, where
  LinkML mints them under `{id}/` (`SchemaView.get_uri`). Both count as
  its own, so a `slot_uri` written either way stays native; moving
  panschema's minting to `{id}/` renames every element of such a schema,
  a change of its own. An imported file with no default prefix already
  mints in the root's namespace, so its slots are judged against the
  root's.
- The left-out metaslots are listed twice, once where the OWL writer
  emits them and once in the report, so a metaslot the writer later
  emits on a declaration must join the report's list too.
- The loader pins an imported slot's native IRI twice, as its `slot_uri`
  where it has none and as its `definition_uri`. Reading a slot's IRI as
  `slot_uri`, else `definition_uri`, else the default would let the
  `slot_uri` pin go, and the merged schema would stop stating a
  `slot_uri` LinkML would not; it changes no IRI, but touches every
  reader of `slot_uri`, so it is left for its own change.
- A foreign term's label, comment, aliases, and `see_also` are left off
  without a warning: they document the slot, which the schema docs still
  show, and every slot at a borrowed term would otherwise warn.
- Reading the OWL back loses what only the left-out triples carried: the
  OWL reader names a borrowed term's slot by its local name and, with no
  domain, attaches it to no class. Class restrictions would carry both.
  The slot stays borrowed on the way back, since the reader gives a
  property outside the ontology's namespace no `definition_uri`.
- An imported slot whose `slot_uri` is a CURIE is read under the
  importing schema's prefix bindings, which win a prefix collision; a
  library that rebinds a prefix the root binds differently can have its
  slot judged against the root's reading of it.
- Two slots mapped to one foreign term with different property kinds give
  the term both types, as two slots sharing any `slot_uri` already do.
