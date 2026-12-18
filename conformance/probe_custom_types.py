"""Ask the reference implementation what a slot ranged on a custom type says in OWL, in SHACL, and to the validator.

Run with `uv run --project conformance conformance/probe_custom_types.py`.
A schema declares custom types: one with a `pattern`, one built on it
with a pattern of its own, one built on it with none, one with an XSD
`uri` of its own, one with value bounds, one built on that with a wider
bound, one with a `uri` outside XSD, a number with a `uri` outside XSD, a
string whose `uri` is `xsd:dateTime`, root types with a `uri` and a
`base` and no `typeof` (one per base, one whose `base` is `str` and whose
`uri` is `xsd:integer`, one whose `base` is `NCName`, and one built on
by another type), derived types that state a `base` of their own (a
string under `integer`, an integer under `string`, and a type built on
the first), an integer with a `pattern`, and a type whose `uri` is a
class's IRI. A class has a slot ranged on each, one that adds a slot
`pattern` to a typed slot, two string slots with a `pattern` of their own
(one with no anchor, one with an anchor on each of two branches), one
that adds a wider slot bound,
one that bounds the number, and one whose union branch names a type and
has a union of its own. It goes through `gen-owl`, `gen-shacl`,
`gen-json-schema`, `gen-pydantic`, and `gen-sqltables`, one record of it
through `linkml-convert` (data to Turtle), and single values through
`linkml.validator`. A second schema makes a type the default range and
names it, and a type that is not the default, in a union branch that has
a union of its own. More schemas each declare one type alone, since
LinkML's runtime refuses some of them: a root type with no `base`, a
root and a derived type whose `base` LinkML does not know, and a root
type per other spelling of a `base` (`bool`, `integer`, `double`,
`decimal`, `xsddate`, `Identifier`). The probe prints:

- what `gen-owl` says about each type, and the kind and range of each
  slot, by default and with types as literals (is a type an
  `rdfs:Datatype`, restricting what? what is a typed slot's
  `rdfs:range`? what does it declare at an XSD datatype a type's `uri`
  names, and at a class's IRI a type's `uri` names?);
- each property shape's constraints (which datatype? whose `pattern`,
  and is it there for a number? are a type's bounds there, and a slot's
  bound beside a datatype outside XSD?);
- the JSON type, Python annotation, and SQL column each root type
  becomes (does its `base` decide, or its `uri`?);
- the record's literals (which datatype does a value under a type
  carry, and is a value the datatype cannot hold still written as one?),
  and whether `linkml-convert` writes a record whose value the
  validator takes at a derived type that states a `base` of its own;
- whether the validator takes each value (does a type's pattern bind,
  and bind a number? does a derived type's pattern replace its base's or
  add to it, and a slot's pattern the type's? do a type's bounds bind,
  and does a wider bound on a derived type or a slot replace them? does
  a type's `uri` decide anything, and does a root type's `base`? does
  a derived type's own `base` outrank the type it is built on, and does
  a `base` imply a pattern? does a pattern with no `^` find a match
  anywhere, and does an anchor bind its own branch or the whole?);
- whether the validator applies a type's pattern at a union branch that
  names the type, where the type is the default range and where it is
  not;
- what the validator, `gen-pydantic`, and `linkml-convert` make of each
  type declared alone (which spellings of a `base` does the validator
  read, and which does the runtime build?).

panschema's OWL and SHACL writers (`panschema/src/rdf_serializers.rs`)
and `verify` are compared against this.
"""

import json
import re
import subprocess
import sys
import tempfile
import warnings
from pathlib import Path

from linkml.generators.jsonschemagen import JsonSchemaGenerator
from linkml.generators.owlgen import OwlSchemaGenerator
from linkml.generators.pydanticgen import PydanticGenerator
from linkml.generators.shaclgen import ShaclGenerator
from linkml.generators.sqltablegen import SQLTableGenerator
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
  RootNum:
    uri: xsd:integer
    base: str
  RootInt:
    uri: ex:RootInt
    base: int
  RootFloat:
    uri: ex:RootFloat
    base: float
  RootBool:
    uri: ex:RootBool
    base: Bool
  RootDay:
    uri: ex:RootDay
    base: XSDDate
  UnderRoot:
    typeof: RootInt
  RootDouble:
    uri: xsd:double
    base: float
  Measure:
    uri: ex:Measure
    base: str
  Respelled:
    typeof: integer
    base: str
  Recounted:
    typeof: string
    base: int
  UnderRespelled:
    typeof: Respelled
  RootName:
    uri: ex:RootName
    base: NCName
  Port:
    typeof: integer
    pattern: '^[0-9]{{4}}$'
  Punned:
    typeof: double
    uri: ex:Box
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
      nine: {{pattern: '9'}}
      ends: {{pattern: '^a|b$'}}
      ratio: {{range: Quotient, minimum_value: 0, maximum_value: 1}}
      stamp: {{range: Stamp}}
      root: {{range: RootCode}}
      rootnum: {{range: RootNum}}
      rootint: {{range: RootInt}}
      rootfloat: {{range: RootFloat}}
      rootbool: {{range: RootBool}}
      rootday: {{range: RootDay}}
      underroot: {{range: UnderRoot}}
      rootdouble: {{range: RootDouble}}
      punned: {{range: Punned}}
      rebased_str: {{range: Respelled}}
      rebased_int: {{range: Recounted}}
      rebased_under: {{range: UnderRespelled}}
      rootname: {{range: RootName}}
      layered: {{any_of: [{{range: Measure, any_of: [{{range: decimal}}, {{range: date}}]}}]}}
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

# Types LinkML's runtime may not build, each alone, since a generator that
# refuses one refuses the whole schema: a root type with a `uri` and
# neither a `base` nor a `typeof`, a root and a derived type whose `base`
# names no Python type, and root types whose `base` is spelled another way
# than LinkML's own types spell theirs.
ALONE = (
    ("RootUri", "uri: xsd:integer"),
    ("RootOdd", "uri: ex:RootOdd, base: Nonsense"),
    ("DerivedOdd", "typeof: integer, base: Nonsense"),
    ("Flag", "uri: ex:Flag, base: bool"),
    ("Num", "uri: ex:Num, base: integer"),
    ("Dbl", "uri: ex:Dbl, base: double"),
    ("Dec", "uri: ex:Dec, base: decimal"),
    ("Day", "uri: ex:Day, base: xsddate"),
    ("Ident", "uri: ex:Ident, base: Identifier"),
)

# A value of each kind, to see which a type takes.
ALONE_VALUES = (7, 0.5, True, "abc", "2024-01-01")


def alone_schema(type_name: str, declaration: str) -> str:
    """A schema whose one typed slot, `value`, is ranged on the type."""
    return f"""id: https://example.org/t
name: t
prefixes:
  linkml: https://w3id.org/linkml/
  ex: {NS}
  xsd: http://www.w3.org/2001/XMLSchema#
imports: [linkml:types]
default_prefix: ex
default_range: string
types:
  {type_name}: {{{declaration}}}
classes:
  Box:
    tree_root: true
    attributes:
      widgets: {{range: Widget, multivalued: true, inlined_as_list: true}}
  Widget:
    attributes:
      id: {{identifier: true}}
      value: {{range: {type_name}}}
"""


SLOTS = ("zip", "local", "plain", "tally", "small", "wider", "raised", "code", "ones", "ratio", "stamp", "root", "rootnum", "rootint", "rootfloat", "rootbool", "rootday", "underroot", "rootdouble", "rebased_str", "rebased_int", "rebased_under", "rootname", "layered", "port", "either", "measure", "punned")
TYPES = ("Zip", "LocalZip", "PlainZip", "Tally", "Small", "Wider", "Code", "Quotient", "Stamp", "RootCode", "RootNum", "RootInt", "RootFloat", "RootBool", "RootDay", "UnderRoot", "RootDouble", "Respelled", "Recounted", "UnderRespelled", "RootName", "Port")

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
    rootnum: '7'
    rootint: 7
    rootfloat: 0.5
    rootbool: true
    rootday: '2024-01-01'
    underroot: 7
    rootdouble: 0.5
    rootname: a_b
    layered: '2024-01-02'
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
    ("nine", "1290"),
    ("nine", "1234"),
    ("ends", "ax"),
    ("ends", "xb"),
    ("ends", "xa"),
    ("ratio", 0.5),
    ("ratio", 1.5),
    ("stamp", "tomorrow"),
    ("root", "r-1"),
    ("root", 5),
    ("rootnum", "abc"),
    ("rootnum", "7"),
    ("rootnum", 7),
    ("rootint", 7),
    ("rootint", "7"),
    ("rootint", "abc"),
    ("rootfloat", 0.5),
    ("rootfloat", "x"),
    ("rootbool", True),
    ("rootbool", "yes"),
    ("rootday", "2024-01-01"),
    ("rootday", "tomorrow"),
    ("underroot", 7),
    ("underroot", "abc"),
    ("rootdouble", 0.5),
    ("rootdouble", "x"),
    ("rebased_str", "abc"),
    ("rebased_str", 7),
    ("rebased_int", 7),
    ("rebased_int", "abc"),
    ("rebased_under", "abc"),
    ("rebased_under", 7),
    ("rootname", "a_b"),
    ("rootname", "a b"),
    ("layered", "2024-01-02"),
    ("layered", 5),
    ("layered", "abc"),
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


def alone_report(tmp: Path, type_name: str, declaration: str) -> list[str]:
    """What the validator, gen-json-schema, gen-pydantic, and linkml-convert say of a type in a schema of its own."""
    schema = tmp / f"{type_name}.yaml"
    schema.write_text(alone_schema(type_name, declaration))
    lines = [f"{type_name} {{{declaration}}}"]
    taken = [
        json.dumps(value)
        for value in ALONE_VALUES
        if not validate({"id": "ex:w", "value": value}, str(schema), "Widget").results
    ]
    lines.append(f"  linkml.validator takes: {', '.join(taken) or 'nothing'}")
    json_schema = attempt(lambda: json.loads(JsonSchemaGenerator(str(schema)).serialize()))
    prop = json_schema if isinstance(json_schema, Refused) else json.dumps(json_schema["$defs"]["Widget"]["properties"]["value"], sort_keys=True)
    lines.append(f"  gen-json-schema value: {prop}")
    pydantic = attempt(lambda: PydanticGenerator(str(schema)).serialize())
    annotation = pydantic if isinstance(pydantic, Refused) else next(
        (line.split(":", 1)[1].split("=", 1)[0].strip() for line in pydantic.splitlines() if line.strip().startswith("value:")),
        "absent",
    )
    lines.append(f"  gen-pydantic value: {annotation}")
    data = tmp / f"{type_name}-d.yaml"
    data.write_text("widgets:\n  - id: ex:w1\n")
    _, done = convert(schema, data, tmp / f"{type_name}-d.ttl")
    lines.append(f"  linkml-convert: {'converted' if done.returncode == 0 else refusal(done)}")
    return lines


# Values LinkML's validator takes at a derived type that states a `base`
# of its own, each in a record of its own: `linkml-convert` may refuse it.
REBASED_DATA = {
    "w2": "widgets:\n  - id: ex:w2\n    rebased_str: abc\n",
    "w3": "widgets:\n  - id: ex:w3\n    rebased_int: 7\n",
}


def convert(schema: Path, data: Path, out: Path):
    """`linkml-convert` of `data` to Turtle: the graph, or None, and the run."""
    done = subprocess.run(
        [str(Path(sys.executable).parent / "linkml-convert"), "-s", str(schema), "-C", "Box", "-t", "ttl", "-o", str(out), str(data)],
        capture_output=True,
        text=True,
    )
    return (Graph().parse(out, format="turtle") if done.returncode == 0 else None), done


def refusal(done) -> str:
    """The message a refused run printed, else its last line, less any path on this machine."""
    said = done.stderr.strip().splitlines() or [f"exit {done.returncode}"]
    message = next((line.strip() for line in said if line.strip().startswith("'message':")), said[-1])
    return re.sub(r" \(/[^)]*\)", "", message)


def attempt(generate):
    """A generator's output, or the last line of its refusal."""
    try:
        return generate()
    except Exception as refusal:  # noqa: BLE001 - any refusal is a finding
        said = str(refusal).splitlines() or [type(refusal).__name__]
        return Refused(said[-1])


class Refused(str):
    """The message a generator refused with."""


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
        json_schema = attempt(lambda: json.loads(JsonSchemaGenerator(str(schema)).serialize()))
        pydantic = attempt(lambda: PydanticGenerator(str(schema)).serialize())
        ddl = attempt(lambda: SQLTableGenerator(str(schema)).generate_ddl())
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
        alone = [alone_report(Path(tmp), *entry) for entry in ALONE]
        data = Path(tmp) / "d.yaml"
        data.write_text(DATA)
        records, done = convert(schema, data, Path(tmp) / "d.ttl")
        conversions = [("w1", records, done)]
        for record, text in REBASED_DATA.items():
            rebased = Path(tmp) / f"{record}.yaml"
            rebased.write_text(text)
            conversions.append((record, *convert(schema, rebased, Path(tmp) / f"{record}.ttl")))

    for label, g in (("gen-owl", owl), ("gen-owl --no-type-objects --no-metaclasses", literal_owl)):
        print(f"{label}: each type")
        for t in TYPES:
            print(f"  {t}: {'; '.join(held(g, URIRef(NS + t))) or 'nothing'}")
        print(f"{label}: each XSD datatype a type's `uri` names, and the class Punned's `uri` names")
        for term in (XSD.nonNegativeInteger, XSD.dateTime, XSD.integer, XSD.double):
            print(f"  {name(g, term)}: {'; '.join(held(g, term)) or 'nothing'}")
        box_types = sorted(name(g, kind) for kind in g.objects(URIRef(NS + "Box"), RDF.type))
        print(f"  ex:Box: rdf:type {', '.join(box_types)}")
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

    print("gen-json-schema, gen-pydantic, gen-sqltables: each root-typed slot")
    for label, out in (("gen-json-schema", json_schema), ("gen-pydantic", pydantic), ("gen-sqltables", ddl)):
        if isinstance(out, Refused):
            print(f"  {label} refused: {out}")
    for slot in (s for s in SLOTS if s.startswith(("root", "under", "rebased"))):
        prop = "refused" if isinstance(json_schema, Refused) else json.dumps(json_schema["$defs"]["Widget"]["properties"].get(slot), sort_keys=True)
        annotation = "refused" if isinstance(pydantic, Refused) else next(
            (line.split(":", 1)[1].split("=", 1)[0].strip() for line in pydantic.splitlines() if line.strip().startswith(f"{slot}:")),
            "absent",
        )
        column = "refused" if isinstance(ddl, Refused) else next(
            (line.strip().rstrip(",") for line in ddl.splitlines() if line.strip().startswith(f"{slot} ")),
            "absent",
        )
        print(f"  {slot}: json {prop}; pydantic {annotation}; sql {column}")

    print("linkml.validator: one value at a typed slot")
    for slot, value, results in verdicts:
        print(f"  {slot} = {json.dumps(value)}: {'rejected' if results else 'valid'}")

    print("linkml.validator: a union branch naming a type, with a union of its own")
    for slot, value, results in defaulted_verdicts:
        print(f"  {slot} = {json.dumps(value)}: {'rejected' if results else 'valid'}")

    print("a type in a schema of its own")
    for lines in alone:
        print("\n".join(f"  {line}" for line in lines))

    for record, graph, run in conversions:
        print(f"linkml-convert: the record ex:{record}")
        if graph is None:
            print(f"  refused: {refusal(run)}")
            continue
        print("\n".join(f"  {row}" for row in held(graph, URIRef(NS + record))))


if __name__ == "__main__":
    main()
