"""Ask the reference implementation what a slot ranged on a custom type says in OWL, in SHACL, and to the validator.

Run with `uv run --project conformance conformance/probe_custom_types.py`.
A schema declares custom types: one with a `pattern`, one built on it
with a pattern of its own, one built on it with none, one with an XSD
`uri` of its own, one with value bounds, one built on that with a wider
bound, one with a `uri` outside XSD, a number with a `uri` outside XSD, a
string whose `uri` is `xsd:dateTime`, a root type with a `uri` and a
`base` and no `typeof`, and an integer with a `pattern`. A class has a
slot ranged on each, one that adds a slot `pattern` to a typed slot, one
that adds a wider slot bound, and one that bounds the number. It goes
through `gen-owl` and `gen-shacl`, one record of it through
`linkml-convert` (data to Turtle), and single values through
`linkml.validator`. A second schema makes a type the default range and
names it, and a type that is not the default, in a union branch that has
a union of its own. The probe prints:

- what `gen-owl` says about each type, and the kind and range of each
  slot, by default and with types as literals (is a type an
  `rdfs:Datatype`, restricting what? what is a typed slot's
  `rdfs:range`?);
- each property shape's constraints (which datatype? whose `pattern`,
  and is it there for a number? are a type's bounds there, and a slot's
  bound beside a datatype outside XSD?);
- the record's literals (which datatype does a value under a type
  carry, and is a value the datatype cannot hold still written as one?);
- whether the validator takes each value (does a type's pattern bind,
  and bind a number? does a derived type's pattern replace its base's or
  add to it, and a slot's pattern the type's? do a type's bounds bind,
  and does a wider bound on a derived type or a slot replace them? does
  a type's `uri` decide anything, and does a root type's `base`?);
- whether the validator applies a type's pattern at a union branch that
  names the type, where the type is the default range and where it is
  not.

panschema's OWL and SHACL writers (`panschema/src/rdf_serializers.rs`)
and `verify` are compared against this.
"""

import json
import subprocess
import sys
import tempfile
import warnings
from pathlib import Path

from linkml.generators.owlgen import OwlSchemaGenerator
from linkml.generators.shaclgen import ShaclGenerator
from linkml.validator import validate
from rdflib import BNode, Graph, Literal, URIRef
from rdflib.namespace import OWL, RDF, RDFS, SH, XSD

NS = "https://example.org/t/"

SCHEMA = f"""id: https://example.org/t
name: t
prefixes:
  linkml: https://w3id.org/linkml/
  ex: {NS}
  xsd: http://www.w3.org/2001/XMLSchema#
imports: [linkml:types]
default_prefix: ex
default_range: string
types:
  Zip:
    typeof: string
    pattern: '^[0-9]{{5}}$'
  LocalZip:
    typeof: Zip
    pattern: '^9'
  PlainZip:
    typeof: Zip
  Tally:
    typeof: integer
    uri: xsd:nonNegativeInteger
  Small:
    typeof: integer
    minimum_value: 1
    maximum_value: 10
  Wider:
    typeof: Small
    maximum_value: 20
  Code:
    typeof: string
    uri: ex:Code
  Quotient:
    typeof: double
    uri: ex:Quotient
  Stamp:
    typeof: string
    uri: xsd:dateTime
  RootCode:
    uri: ex:RootCode
    base: str
  Port:
    typeof: integer
    pattern: '^[0-9]{{4}}$'
classes:
  Box:
    tree_root: true
    attributes:
      widgets: {{range: Widget, multivalued: true, inlined_as_list: true}}
  Widget:
    attributes:
      id: {{identifier: true}}
      zip: {{range: Zip}}
      local: {{range: LocalZip}}
      plain: {{range: PlainZip}}
      tally: {{range: Tally}}
      small: {{range: Small}}
      wider: {{range: Wider}}
      raised: {{range: Small, maximum_value: 20}}
      code: {{range: Code}}
      ones: {{range: Zip, pattern: '^1'}}
      ratio: {{range: Quotient, minimum_value: 0, maximum_value: 1}}
      stamp: {{range: Stamp}}
      root: {{range: RootCode}}
      port: {{range: Port}}
      either: {{any_of: [{{range: Small}}, {{range: date}}]}}
      measure: {{any_of: [{{range: Small}}, {{range: decimal}}]}}
"""

# A type as the schema's default range, named by a union branch that has a
# union of its own, beside a branch naming a type that is not the default.
DEFAULTED = f"""id: https://example.org/t
name: t
prefixes:
  linkml: https://w3id.org/linkml/
  ex: {NS}
imports: [linkml:types]
default_prefix: ex
default_range: Zip
types:
  Zip:
    typeof: string
    pattern: '^[0-9]{{5}}$'
  PlainZip:
    typeof: Zip
classes:
  Widget:
    attributes:
      id: {{identifier: true, range: string}}
      nested: {{any_of: [{{range: Zip, any_of: [{{pattern: '^9'}}, {{pattern: '^1'}}]}}]}}
      nested_plain: {{any_of: [{{range: PlainZip, any_of: [{{pattern: '^9'}}, {{pattern: '^1'}}]}}]}}
      nested_kind: {{any_of: [{{range: Zip, any_of: [{{range: integer}}, {{range: string}}]}}]}}
"""

DEFAULTED_VERDICTS = (
    ("nested", "91234"),
    ("nested", "9abc"),
    ("nested", "51234"),
    ("nested_plain", "91234"),
    ("nested_plain", "9abc"),
    ("nested_plain", "51234"),
    ("nested_kind", "12345"),
    ("nested_kind", 12345),
)

SLOTS = ("zip", "local", "plain", "tally", "small", "wider", "raised", "code", "ones", "ratio", "stamp", "root", "port", "either", "measure")
TYPES = ("Zip", "LocalZip", "PlainZip", "Tally", "Small", "Wider", "Code", "Quotient", "Stamp", "RootCode", "Port")

DATA = """widgets:
  - id: ex:w1
    zip: '12345'
    local: '91234'
    plain: '12345'
    tally: 5
    small: 5
    code: c-1
    ones: '12345'
    ratio: 0.5
    stamp: tomorrow
    root: r-1
    port: 8080
    either: 5
    measure: 11
"""

# One value at one slot; `linkml.validator` says whether it is valid.
VERDICTS = (
    ("zip", "12345"),
    ("zip", "abc"),
    ("local", "91234"),
    ("local", "12345"),
    ("local", "9abc"),
    ("plain", "12345"),
    ("plain", "abc"),
    ("tally", 5),
    ("tally", -1),
    ("small", 5),
    ("small", 0),
    ("small", 11),
    ("wider", 15),
    ("wider", 0),
    ("raised", 15),
    ("raised", 0),
    ("ones", "12345"),
    ("ones", "23456"),
    ("ones", "1abc"),
    ("ratio", 0.5),
    ("ratio", 1.5),
    ("stamp", "tomorrow"),
    ("root", "r-1"),
    ("root", 5),
    ("port", 8080),
    ("port", 80),
    ("either", 5),
    ("either", 11),
    ("either", "2024-01-01"),
    ("measure", 5),
    ("measure", 11),
)

PREFIXES = ((NS, "ex:"), (str(SH), "sh:"), (str(RDF), "rdf:"), (str(RDFS), "rdfs:"), (str(XSD), "xsd:"), (str(OWL), "owl:"))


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
        owl = Graph().parse(data=OwlSchemaGenerator(str(schema)).serialize(), format="turtle")
        literal_owl = Graph().parse(
            data=OwlSchemaGenerator(str(schema), type_objects=False, metaclasses=False).serialize(),
            format="turtle",
        )
        shapes = Graph().parse(data=ShaclGenerator(str(schema)).serialize(), format="turtle")
        verdicts = [
            (slot, value, validate({"id": "ex:w", slot: value}, str(schema), "Widget").results)
            for slot, value in VERDICTS
        ]
        defaulted = Path(tmp) / "defaulted.yaml"
        defaulted.write_text(DEFAULTED)
        defaulted_verdicts = [
            (slot, value, validate({"id": "ex:w", slot: value}, str(defaulted), "Widget").results)
            for slot, value in DEFAULTED_VERDICTS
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

    for label, g in (("gen-owl", owl), ("gen-owl --no-type-objects --no-metaclasses", literal_owl)):
        print(f"{label}: each type")
        for t in TYPES:
            print(f"  {t}: {'; '.join(held(g, URIRef(NS + t))) or 'nothing'}")
        print(f"{label}: each slot's kind and range")
        for slot in SLOTS:
            prop = URIRef(NS + slot)
            kinds = sorted(name(g, kind) for kind in g.objects(prop, RDF.type))
            ranges = sorted(name(g, r) for r in g.objects(prop, RDFS.range))
            print(f"  {slot}: {', '.join(kinds) or 'undeclared'}; range {', '.join(ranges) or 'none'}")
        restricted = sorted(name(g, s) for s in g.subjects(OWL.withRestrictions, None))
        print(f"  datatype restrictions: {', '.join(restricted) or 'none'}")

    print("gen-shacl: Widget's property shapes")
    unlisted = (SH.path, SH.order, SH.name, SH.description)
    rows = []
    for prop in shapes.objects(URIRef(NS + "Widget"), SH.property):
        path = name(shapes, shapes.value(prop, SH.path))
        if path.removeprefix("ex:") in SLOTS:
            rows.append(f"  {path}: {'; '.join(held(shapes, prop, unlisted)) or 'nothing'}")
    print("\n".join(sorted(rows)))

    print("linkml.validator: one value at a typed slot")
    for slot, value, results in verdicts:
        print(f"  {slot} = {json.dumps(value)}: {'rejected' if results else 'valid'}")

    print("linkml.validator: a union branch naming a type, with a union of its own")
    for slot, value, results in defaulted_verdicts:
        print(f"  {slot} = {json.dumps(value)}: {'rejected' if results else 'valid'}")

    print("linkml-convert: the record ex:w1")
    if records is None:
        said = done.stderr.strip().splitlines() or [f"exit {done.returncode}"]
        print(f"  refused: {said[-1]}")
        return
    print("\n".join(f"  {row}" for row in held(records, URIRef(NS + "w1"))))


if __name__ == "__main__":
    main()
