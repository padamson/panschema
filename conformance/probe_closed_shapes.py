"""Ask the reference implementation what its closed SHACL shapes admit, and what its RDF puts on a record.

Run with `uv run --project conformance conformance/probe_closed_shapes.py`.
A schema with a concrete class and a concrete subclass of it that takes
a `mixin: true` class and a concrete class as mixins, two classes sharing
one `class_uri` (one abstract), a record with an identifier and a `name`,
and a value object with no identifier goes through `gen-shacl`, `gen-owl`, and `linkml-convert` (data to
Turtle). The probe prints:

- each class's `sh:closed`, `sh:ignoredProperties`, and property paths
  (does a concrete parent ignore the slots its subclass adds, and does a
  class used as a mixin? what does a shared `class_uri` get?), and which
  superclasses `gen-owl` gives the subclass;
- every predicate `linkml-convert` writes on each record (does it write
  `rdfs:label`, or anything besides `rdf:type` and the slots?);
- each record and predicate a closed shape rejects when the data, the OWL,
  and the shapes are loaded together, which is how a SHACL engine finds a
  subclass record through `rdfs:subClassOf`. The check is SHACL's
  closed-shape rule written in SPARQL: a predicate on a target node that is
  neither a property shape's `sh:path` nor in `sh:ignoredProperties`.

panschema's SHACL writer (`panschema/src/rdf_serializers.rs`) and its
record RDF are compared against this.
"""

import subprocess
import sys
import tempfile
import warnings
from pathlib import Path

from linkml.generators.owlgen import OwlSchemaGenerator
from linkml.generators.shaclgen import ShaclGenerator
from rdflib import BNode, Graph, URIRef
from rdflib.namespace import RDF, RDFS, SH

NS = "https://example.org/t/"

SCHEMA = f"""id: https://example.org/t
name: t
prefixes:
  linkml: https://w3id.org/linkml/
  ex: {NS}
imports: [linkml:types]
default_prefix: ex
default_range: string
classes:
  Container:
    tree_root: true
    slots: [items, books]
  Item:
    slots: [id, name, notes]
  Book:
    is_a: Item
    mixins: [Tagged, Stamped]
    slots: [pages]
  Tagged:
    mixin: true
    slots: [tag]
  Stamped:
    slots: [stamp]
  Note:
    slots: [text]
  Person:
    class_uri: ex:Agent
    slots: [name]
  Robot:
    class_uri: ex:Agent
    abstract: true
    slots: [serial]
slots:
  id: {{identifier: true}}
  name: {{}}
  pages: {{range: integer}}
  text: {{}}
  tag: {{}}
  stamp: {{}}
  serial: {{}}
  notes: {{range: Note, multivalued: true, inlined: true, inlined_as_list: true}}
  items: {{range: Item, multivalued: true, inlined: true, inlined_as_list: true}}
  books: {{range: Book, multivalued: true, inlined: true, inlined_as_list: true}}
"""

DATA = """items:
  - id: ex:i1
    name: Lamp
    notes:
      - text: fragile
books:
  - id: ex:b1
    name: Dune
    pages: 412
    tag: classic
    stamp: first edition
"""

CLOSED_VIOLATIONS = """
SELECT DISTINCT ?shape ?record ?p WHERE {
  ?shape a sh:NodeShape ; sh:closed true ; sh:targetClass ?class .
  ?record rdf:type/rdfs:subClassOf* ?class .
  ?record ?p ?o .
  FILTER NOT EXISTS { ?shape sh:property/sh:path ?p }
  FILTER NOT EXISTS { ?shape sh:ignoredProperties/rdf:rest*/rdf:first ?p }
}
"""


def name(term) -> str:
    if isinstance(term, BNode):
        return "blank node"
    text = str(term)
    for prefix, short in ((NS, "ex:"), (str(RDF), "rdf:"), (str(RDFS), "rdfs:"), (str(SH), "sh:")):
        if text.startswith(prefix):
            return short + text[len(prefix) :]
    return text


def list_items(g: Graph, head) -> list:
    items = []
    while head is not None and head != RDF.nil:
        items.append(g.value(head, RDF.first))
        head = g.value(head, RDF.rest)
    return items


def main() -> None:
    warnings.simplefilter("ignore")
    with tempfile.TemporaryDirectory() as tmp:
        schema = Path(tmp) / "t.yaml"
        schema.write_text(SCHEMA)
        data = Path(tmp) / "data.yaml"
        data.write_text(DATA)
        out = Path(tmp) / "data.ttl"
        convert = Path(sys.executable).parent / "linkml-convert"
        subprocess.run(
            [str(convert), "-s", str(schema), "-C", "Container", "-t", "ttl", "-o", str(out), str(data)],
            check=True,
            capture_output=True,
        )
        records = Graph().parse(out, format="turtle")
        shapes = Graph().parse(data=ShaclGenerator(str(schema)).serialize(), format="turtle")
        owl = Graph().parse(data=OwlSchemaGenerator(str(schema)).serialize(), format="turtle")

    print("gen-shacl")
    for cls in ("Container", "Item", "Book", "Tagged", "Stamped", "Note", "Agent"):
        shape = URIRef(NS + cls)
        closed = ", ".join(sorted(str(o) for o in shapes.objects(shape, SH.closed))) or "absent"
        lists = [sorted(name(i) for i in list_items(shapes, h)) for h in shapes.objects(shape, SH.ignoredProperties)]
        ignored = "; ".join(", ".join(items) for items in sorted(lists)) or "absent"
        paths = sorted(name(o) for p in shapes.objects(shape, SH.property) for o in shapes.objects(p, SH.path))
        print(f"  {cls}: sh:closed {closed}; sh:ignoredProperties {ignored}; sh:path {', '.join(paths)}")
    owl_mixins = sorted(name(o) for o in owl.objects(URIRef(NS + "Book"), RDFS.subClassOf) if isinstance(o, URIRef))
    print(f"gen-owl: Book rdfs:subClassOf {', '.join(owl_mixins)}")

    print("linkml-convert (data to Turtle)")
    subjects = {s for s in records.subjects() if (s, RDF.type, None) in records}
    lines = []
    for subject in subjects:
        types = sorted(name(t) for t in records.objects(subject, RDF.type))
        predicates = sorted({name(p) for p in records.predicates(subject)})
        lines.append(f"  {name(subject)} ({', '.join(types)}): {', '.join(predicates)}")
    for line in sorted(lines):
        print(line)
    untyped = sorted({name(s) for s in records.subjects() if (s, RDF.type, None) not in records})
    print(f"  subjects with no rdf:type: {', '.join(untyped) or 'none'}")

    merged = records + shapes + owl
    rows = merged.query(CLOSED_VIOLATIONS, initNs={"sh": SH, "rdf": RDF, "rdfs": RDFS})
    found = sorted(f"{name(r.shape)} rejects {name(r.p)} on {name(r.record)}" for r in rows)
    print("closed-shape violations (data + OWL + shapes)")
    for line in found or ["none"]:
        print(f"  {line}")


if __name__ == "__main__":
    main()
