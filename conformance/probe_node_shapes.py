"""Ask the reference implementation what it names a class's SHACL node shape, and what it says on it.

Run with `uv run --project conformance conformance/probe_node_shapes.py`.
A schema with a concrete class, an abstract class, a mixin, a subclass of
both, and a class whose `class_uri` lies in another vocabulary goes through
`gen-shacl`. For each class the probe prints:

- the node shape's IRI, and whether it is the class's own IRI;
- its `sh:targetClass` values;
- its `sh:closed` value and its `sh:ignoredProperties` list;
- every other predicate it carries, and the predicates on its property shapes.

It also prints every IRI in the schema's own namespace, so a shape IRI
minted beside the class IRIs shows up. panschema's SHACL writer
(`panschema/src/rdf_serializers.rs`) is compared against this.
"""

import tempfile
import warnings
from pathlib import Path

from linkml.generators.shaclgen import ShaclGenerator
from rdflib import BNode, Graph, URIRef
from rdflib.namespace import RDF, SH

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
classes:
  Shelf:
    tree_root: true
    slots: [id, label]
  Thing:
    abstract: true
    slots: [id]
  Tagged:
    mixin: true
    slots: [tag]
  Book:
    is_a: Thing
    mixins: [Tagged]
    slots: [label]
  Person:
    class_uri: schema:Person
    slots: [id, label]
slots:
  id: {{identifier: true}}
  label: {{}}
  tag: {{}}
"""

CLASSES = {
    "Shelf": NS + "Shelf",
    "Thing (abstract)": NS + "Thing",
    "Tagged (mixin)": NS + "Tagged",
    "Book (is_a Thing, mixin Tagged)": NS + "Book",
    "Person (class_uri schema:Person)": SDO + "Person",
}


def name(term) -> str:
    if isinstance(term, BNode):
        return "blank node"
    text = str(term)
    for prefix, short in ((NS, "ex:"), (SDO, "schema:"), (str(SH), "sh:"), (str(RDF), "rdf:")):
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
        path = Path(tmp) / "t.yaml"
        path.write_text(SCHEMA)
        text = ShaclGenerator(str(path)).serialize()
    g = Graph().parse(data=text, format="turtle")
    shapes = set(g.subjects(RDF.type, SH.NodeShape))
    terms = sorted({name(t) for triple in g for t in triple if isinstance(t, URIRef) and str(t).startswith(NS)})
    print(f"IRIs in ex: {', '.join(terms)}")
    print(f"node shapes: {', '.join(sorted(name(s) for s in shapes))}")
    for label, iri in CLASSES.items():
        targeting = sorted(s for s in shapes if (s, SH.targetClass, URIRef(iri)) in g)
        own = URIRef(iri) in shapes
        shape = URIRef(iri) if own else (targeting[0] if targeting else None)
        print(label)
        if shape is None:
            print("  no node shape is the class IRI or targets it")
            continue
        print(f"  node shape: {name(shape)} (the class IRI: {own})")
        print(f"  sh:targetClass: {', '.join(sorted(name(o) for o in g.objects(shape, SH.targetClass))) or 'none'}")
        print(f"  sh:closed: {', '.join(str(o) for o in g.objects(shape, SH.closed)) or 'absent'}")
        ignored = [name(i) for head in g.objects(shape, SH.ignoredProperties) for i in list_items(g, head)]
        print(f"  sh:ignoredProperties: {', '.join(sorted(ignored)) or 'absent'}")
        listed = {RDF.type, SH.targetClass, SH.closed, SH.ignoredProperties, SH.property}
        others = sorted({name(p) for p in g.predicates(shape) if p not in listed})
        print(f"  other predicates: {', '.join(others) or 'none'}")
        props = list(g.objects(shape, SH.property))
        paths = sorted(name(o) for p in props for o in g.objects(p, SH.path))
        print(f"  property shapes: {len(props)}, all blank: {all(isinstance(p, BNode) for p in props)}")
        print(f"  their sh:path: {', '.join(paths)}")
        on_props = sorted({name(q) for p in props for q in g.predicates(p)})
        print(f"  predicates on them: {', '.join(on_props)}")


if __name__ == "__main__":
    main()
