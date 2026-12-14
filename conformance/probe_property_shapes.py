"""Ask the reference implementation what a property shape says about cardinality, an enum, and an `any_of` union.

Run with `uv run --project conformance conformance/probe_property_shapes.py`.
A class with single-valued and multivalued slots (with and without
cardinality bounds), an enum-ranged slot whose enum has one value with a
`meaning` and one without, class-ranged slots, `any_of` unions of classes,
of scalars, and of both with an enum, and a rule triggered by an enum value
goes through `gen-shacl`, and one record of it through `linkml-convert`
(data to Turtle). The probe prints:

- each property shape's constraints (does a single-valued slot get
  `sh:maxCount 1`? what does `any_of` become, and what is each member?);
- whether the node shape carries anything for the rule;
- the record's triples (is an enum value an IRI or a literal? what is a
  value under an `any_of`?).

panschema's SHACL writer and its record RDF
(`panschema/src/rdf_serializers.rs`) are compared against this.
"""

import subprocess
import sys
import tempfile
import warnings
from pathlib import Path

from linkml.generators.shaclgen import ShaclGenerator
from rdflib import BNode, Graph, Literal, URIRef
from rdflib.namespace import RDF, SH, XSD

NS = "https://example.org/t/"
SDO = "http://schema.org/"

SCHEMA = f"""id: https://example.org/t
name: t
prefixes:
  linkml: https://w3id.org/linkml/
  ex: {NS}
  schema: {SDO}
imports: [linkml:types]
default_prefix: ex
default_range: string
enums:
  Grade:
    permissible_values:
      good: {{}}
      poor: {{meaning: schema:Poor}}
classes:
  Box:
    tree_root: true
    attributes:
      parcels: {{range: Parcel, multivalued: true, inlined_as_list: true}}
      crates: {{range: Crate, multivalued: true, inlined_as_list: true}}
  Crate:
    attributes:
      id: {{identifier: true}}
  Parcel:
    attributes:
      id: {{identifier: true}}
      weight: {{range: integer}}
      label: {{required: true}}
      tags: {{multivalued: true}}
      stamps: {{multivalued: true, maximum_cardinality: 3}}
      pair: {{multivalued: true, minimum_cardinality: 2, maximum_cardinality: 2}}
      grade: {{range: Grade}}
      grades: {{range: Grade, multivalued: true}}
      holder: {{range: Crate}}
      holders: {{range: Crate, multivalued: true}}
      either: {{any_of: [{{range: Crate}}, {{range: Parcel}}]}}
      scalar_either: {{any_of: [{{range: integer}}, {{range: string}}]}}
      mixed: {{any_of: [{{range: Crate}}, {{range: integer}}, {{range: Grade}}]}}
      many_either: {{multivalued: true, any_of: [{{range: Crate}}, {{range: Parcel}}]}}
      note: {{}}
    rules:
      - preconditions: {{slot_conditions: {{grade: {{equals_string: poor}}}}}}
        postconditions: {{slot_conditions: {{note: {{required: true}}}}}}
"""

DATA = """crates: [{id: ex:c1}]
parcels:
  - id: ex:p1
    label: L
    weight: 3
    pair: [a, b]
    grade: poor
    grades: [good, poor]
    holder: ex:c1
    either: ex:c1
    scalar_either: 4
    mixed: good
    tags: [a, b]
    note: n
"""

PREFIXES = ((NS, "ex:"), (SDO, "schema:"), (str(SH), "sh:"), (str(RDF), "rdf:"), (str(XSD), "xsd:"))


def name(g: Graph, term) -> str:
    """A term as text, with a list or a blank node written as what it holds."""
    if isinstance(term, Literal):
        return f'"{term}"' + (f"^^{name(g, term.datatype)}" if term.datatype else "")
    if isinstance(term, BNode):
        if (term, RDF.first, None) in g:
            items = []
            while term is not None and term != RDF.nil:
                items.append(name(g, g.value(term, RDF.first)))
                term = g.value(term, RDF.rest)
            return "( " + " ".join(items) + " )"
        return "[ " + "; ".join(held(g, term)) + " ]"
    text = str(term)
    for prefix, short in PREFIXES:
        if text.startswith(prefix):
            return short + text[len(prefix) :]
    return text


def held(g: Graph, node, skip=()) -> list[str]:
    """What `node` holds, one `predicate object` per entry, sorted."""
    return sorted(f"{name(g, p)} {name(g, o)}" for p, o in g.predicate_objects(node) if p not in skip)


def main() -> None:
    warnings.simplefilter("ignore")
    with tempfile.TemporaryDirectory() as tmp:
        schema = Path(tmp) / "t.yaml"
        schema.write_text(SCHEMA)
        shapes = Graph().parse(data=ShaclGenerator(str(schema)).serialize(), format="turtle")
        data = Path(tmp) / "d.yaml"
        data.write_text(DATA)
        out = Path(tmp) / "d.ttl"
        convert = Path(sys.executable).parent / "linkml-convert"
        done = subprocess.run(
            [str(convert), "-s", str(schema), "-C", "Box", "-t", "ttl", "-o", str(out), str(data)],
            capture_output=True,
            text=True,
        )
        records = Graph().parse(out, format="turtle") if done.returncode == 0 else None

    parcel = URIRef(NS + "Parcel")
    unlisted = (SH.path, SH.order, SH.name, SH.description)
    print("gen-shacl: Parcel's property shapes")
    rows = []
    for prop in shapes.objects(parcel, SH.property):
        path = name(shapes, shapes.value(prop, SH.path))
        rows.append(f"  {path}: {'; '.join(held(shapes, prop, unlisted)) or 'nothing'}")
    print("\n".join(sorted(rows)))
    listed = {RDF.type, SH.targetClass, SH.closed, SH.ignoredProperties, SH.property, SH.name, SH.description}
    others = sorted({name(shapes, p) for p in shapes.predicates(parcel) if p not in listed})
    print(f"gen-shacl: anything on Parcel's node shape for the rule: {', '.join(others) or 'nothing'}")

    print("linkml-convert: the record ex:p1")
    if records is None:
        said = done.stderr.strip().splitlines() or [f"exit {done.returncode}"]
        print(f"  refused: {said[-1]}")
        return
    record = URIRef(NS + "p1")
    print("\n".join(f"  {row}" for row in held(records, record)))


if __name__ == "__main__":
    main()
