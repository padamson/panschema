"""Ask the reference implementation what a property shape says about cardinality, an enum, and an `any_of` union.

Run with `uv run --project conformance conformance/probe_property_shapes.py`.
A class with single-valued and multivalued slots (with and without
cardinality bounds), an enum-ranged slot whose enum has one value with a
`meaning` and one without, class-ranged slots, `any_of` unions of classes,
of scalars, of both with an enum, of branches with a pattern or value
bounds, and of branches that name no range, and a rule triggered by an enum value
goes through `gen-shacl`, `gen-json-schema`, and `gen-owl`, and one record
of it through `linkml-convert` (data to Turtle). A second class narrows inherited
slots in `slot_usage`: a union over a slot with a range, a range over a
union, the default range, and a union over a slot the default range fills.
The probe prints:

- each property shape's constraints (does a single-valued slot get
  `sh:maxCount 1`? what does `any_of` become, and what is each member?);
- what `gen-json-schema` writes at each union slot, and whether
  `linkml.validator` takes a value there (does a branch keep its facets?
  does a range beside a union still bind? is it the default range that
  does not, whatever the default is?);
- whether the node shape carries anything for the rule;
- what kind of property `gen-owl` declares each union slot, and its range;
- the record's triples (is an enum value an IRI or a literal? what is a
  value under an `any_of`?).

panschema's SHACL writer and its record RDF
(`panschema/src/rdf_serializers.rs`) are compared against this.
"""

import json
import subprocess
import sys
import tempfile
import warnings
from pathlib import Path

from linkml.generators.jsonschemagen import JsonSchemaGenerator
from linkml.generators.owlgen import OwlSchemaGenerator
from linkml.generators.shaclgen import ShaclGenerator
from linkml.validator import validate
from rdflib import BNode, Graph, Literal, URIRef
from rdflib.namespace import OWL, RDF, RDFS, SH, XSD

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
  Level:
    permissible_values: {{'1': {{}}, '2': {{}}}}
classes:
  Box:
    tree_root: true
    attributes:
      parcels: {{range: Parcel, multivalued: true, inlined_as_list: true}}
      crates: {{range: Crate, multivalued: true, inlined_as_list: true}}
  Crate:
    attributes:
      id: {{identifier: true}}
  Bin:
    attributes:
      id: {{identifier: true, any_of: [{{range: integer}}]}}
  Ticket:
    attributes:
      id: {{identifier: true, range: integer}}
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
      bounded:
        any_of:
          - {{range: integer, minimum_value: 1, maximum_value: 9}}
          - {{range: string, pattern: "^x"}}
      shaped: {{any_of: [{{pattern: "^a"}}, {{pattern: "^b"}}]}}
      capped: {{maximum_value: 100, any_of: [{{range: integer}}, {{range: string}}]}}
      level: {{range: Level}}
      leveled: {{any_of: [{{range: Level}}, {{range: integer, minimum_value: 10}}]}}
      where: {{any_of: [{{range: Bin}}, {{range: boolean}}]}}
      boxed: {{range: Crate, any_of: [{{range: integer}}, {{range: string}}]}}
      numbered: {{range: Crate, any_of: [{{range: integer}}]}}
      ticket: {{range: Ticket}}
      counted: {{range: Ticket, any_of: [{{range: integer}}]}}
      lettered: {{range: Crate, any_of: [{{range: string, pattern: '^x'}}]}}
      nested:
        any_of:
          - any_of: [{{range: integer, maximum_value: 9}}, {{range: date}}]
          - {{range: boolean}}
      note: {{}}
    rules:
      - preconditions: {{slot_conditions: {{grade: {{equals_string: poor}}}}}}
        postconditions: {{slot_conditions: {{note: {{required: true}}}}}}
  Narrow:
    slots: [ranged, unioned, filled, narrowed]
    slot_usage:
      ranged: {{any_of: [{{range: boolean}}, {{range: string}}]}}
      unioned: {{range: string}}
      filled: {{any_of: [{{range: integer}}, {{range: boolean}}]}}
      narrowed: {{range: integer}}
slots:
  ranged: {{range: integer}}
  unioned: {{any_of: [{{range: integer}}, {{range: string}}]}}
  filled: {{}}
  narrowed: {{any_of: [{{range: integer}}, {{range: string}}]}}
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
    bounded: x1
    shaped: b2
    nested: "2024-01-02"
    tags: [a, b]
    note: n
"""

# A schema whose default range is not `string`: one slot restates the
# default beside its union, the other states a different range.
DEFAULTED = f"""id: https://example.org/d
name: d
prefixes:
  linkml: https://w3id.org/linkml/
  ex: {NS}
imports: [linkml:types]
default_prefix: ex
default_range: integer
classes:
  Thing:
    attributes:
      restated: {{range: integer, any_of: [{{range: boolean}}, {{range: string}}]}}
      stated: {{range: string, any_of: [{{range: boolean}}, {{range: integer}}]}}
"""

# One value at one union slot each, beside what the class requires.
VERDICTS = (
    ("Parcel", "bounded", 5),
    ("Parcel", "bounded", 50),
    ("Parcel", "bounded", "x1"),
    ("Parcel", "bounded", "y1"),
    ("Parcel", "shaped", "a1"),
    ("Parcel", "shaped", "c3"),
    ("Parcel", "nested", 5),
    ("Parcel", "nested", 50),
    ("Parcel", "nested", "2024-01-02"),
    ("Parcel", "nested", True),
    ("Parcel", "nested", "abc"),
    ("Parcel", "nested", 4.5),
    ("Parcel", "mixed", "c9"),
    ("Parcel", "mixed", 4.5),
    ("Parcel", "mixed", True),
    ("Parcel", "mixed", "good"),
    ("Parcel", "capped", "abc"),
    ("Parcel", "capped", 500),
    ("Parcel", "level", 2),
    ("Parcel", "level", "2"),
    ("Parcel", "leveled", 2),
    ("Parcel", "leveled", "2"),
    ("Parcel", "leveled", 12),
    ("Parcel", "where", 42),
    ("Parcel", "where", "b1"),
    ("Parcel", "boxed", 42),
    ("Parcel", "boxed", "c1"),
    ("Parcel", "numbered", "c1"),
    ("Parcel", "lettered", "c1"),
    ("Parcel", "lettered", "x1"),
    ("Parcel", "ticket", 7),
    ("Parcel", "ticket", "7"),
    ("Parcel", "counted", 7),
    ("Parcel", "counted", "7"),
    ("Narrow", "ranged", 4),
    ("Narrow", "ranged", "abc"),
    ("Narrow", "unioned", 4),
    ("Narrow", "filled", 4),
    ("Narrow", "filled", "abc"),
    ("Narrow", "narrowed", 4),
    ("Narrow", "narrowed", "abc"),
)
REQUIRED = {"Parcel": {"id": "ex:p", "label": "L"}, "Narrow": {}, "Thing": {}}
# The same under `default_range: integer`.
DEFAULTED_VERDICTS = (
    ("Thing", "restated", 4),
    ("Thing", "restated", "abc"),
    ("Thing", "stated", 4),
    ("Thing", "stated", "abc"),
)

PREFIXES = ((NS, "ex:"), (SDO, "schema:"), (str(SH), "sh:"), (str(RDF), "rdf:"), (str(XSD), "xsd:"), (str(OWL), "owl:"))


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
        json_schema = json.loads(JsonSchemaGenerator(str(schema)).serialize())
        owl = Graph().parse(data=OwlSchemaGenerator(str(schema)).serialize(), format="turtle")
        verdicts = [
            (cls, slot, value, validate({**REQUIRED[cls], slot: value}, str(schema), cls).results)
            for cls, slot, value in VERDICTS
        ]
        defaulted = Path(tmp) / "d.schema.yaml"
        defaulted.write_text(DEFAULTED)
        defaulted_json = json.loads(JsonSchemaGenerator(str(defaulted)).serialize())
        verdicts += [
            (cls, slot, value, validate({**REQUIRED[cls], slot: value}, str(defaulted), cls).results)
            for cls, slot, value in DEFAULTED_VERDICTS
        ]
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

    unlisted = (SH.path, SH.order, SH.name, SH.description)
    for cls in ("Parcel", "Narrow"):
        print(f"gen-shacl: {cls}'s property shapes")
        rows = []
        for prop in shapes.objects(URIRef(NS + cls), SH.property):
            path = name(shapes, shapes.value(prop, SH.path))
            rows.append(f"  {path}: {'; '.join(held(shapes, prop, unlisted)) or 'nothing'}")
        print("\n".join(sorted(rows)))
    print("gen-json-schema: each union slot")
    for cls, slots in (("Parcel", ("bounded", "shaped", "nested", "capped", "level", "leveled", "where", "boxed")), ("Narrow", ("ranged", "unioned", "filled", "narrowed"))):
        for slot in slots:
            print(f"  {cls}.{slot}: {json.dumps(json_schema['$defs'][cls]['properties'][slot], sort_keys=True)}")
    print("gen-json-schema: a union slot under `default_range: integer`")
    for slot in ("restated", "stated"):
        print(f"  Thing.{slot}: {json.dumps(defaulted_json['$defs']['Thing']['properties'][slot], sort_keys=True)}")
    print("linkml.validator: one value at a union slot (Thing's under `default_range: integer`)")
    for cls, slot, value, results in verdicts:
        print(f"  {cls}.{slot} = {json.dumps(value)}: {'rejected' if results else 'valid'}")
    parcel = URIRef(NS + "Parcel")
    listed = {RDF.type, SH.targetClass, SH.closed, SH.ignoredProperties, SH.property, SH.name, SH.description}
    others = sorted({name(shapes, p) for p in shapes.predicates(parcel) if p not in listed})
    print(f"gen-shacl: anything on Parcel's node shape for the rule: {', '.join(others) or 'nothing'}")

    print("gen-owl: each union attribute's kind and range")
    for slot in ("either", "scalar_either", "mixed", "many_either", "bounded", "shaped", "nested"):
        prop = URIRef(NS + slot)
        kinds = sorted(name(owl, kind) for kind in owl.objects(prop, RDF.type))
        ranges = sorted(name(owl, r) for r in owl.objects(prop, RDFS.range))
        print(f"  {slot}: {', '.join(kinds) or 'undeclared'}; range {', '.join(ranges) or 'none'}")

    print("linkml-convert: the record ex:p1")
    if records is None:
        said = done.stderr.strip().splitlines() or [f"exit {done.returncode}"]
        print(f"  refused: {said[-1]}")
        return
    record = URIRef(NS + "p1")
    print("\n".join(f"  {row}" for row in held(records, record)))


if __name__ == "__main__":
    main()
