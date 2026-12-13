"""Ask the reference implementation how it names the structural nodes of OWL and SHACL.

Run with `uv run --project conformance conformance/probe_structural_nodes.py`.
A schema with an enum, a slot whose range is a union of two types, and a
class rule goes through `gen-owl` and `gen-shacl`. For each output the
probe prints:

- every IRI in the schema's own namespace, which is the set of terms the
  output claims that namespace serves;
- whether each structural node is a blank node or an IRI: the enum's
  value list, the union's member list, the property shapes, the `sh:in`
  and `sh:or` lists, the `sh:or` member shapes, and the rule's nodes;
- whether any IRI is a Skolem IRI (`/.well-known/genid/`);
- whether every blank-node label is an RDFC-1.0 canonical label
  (`c14n<N>`), and whether two runs give byte-identical output.

panschema's OWL and SHACL writers (`panschema/src/rdf_serializers.rs`) are
compared against this.
"""

import re
import tempfile
import warnings
from pathlib import Path

from linkml.generators.owlgen import OwlSchemaGenerator
from linkml.generators.shaclgen import ShaclGenerator
from rdflib import BNode, Graph, URIRef
from rdflib.namespace import OWL, RDF, RDFS, SH

NS = "https://example.org/t/"

SCHEMA = f"""id: https://example.org/t
name: t
prefixes:
  linkml: https://w3id.org/linkml/
  ex: {NS}
imports: [linkml:types]
default_prefix: ex
default_range: string
enums:
  Status:
    permissible_values:
      planned: {{}}
      done: {{}}
classes:
  Shelf:
    tree_root: true
    slots: [id, status, size, label, kind]
    rules:
      - preconditions:
          slot_conditions:
            kind: {{equals_string: big}}
        postconditions:
          slot_conditions:
            size: {{minimum_value: 10}}
slots:
  id: {{identifier: true}}
  status: {{range: Status}}
  size:
    any_of:
      - range: integer
      - range: float
  label: {{}}
  kind: {{}}
"""


def kind(node) -> str:
    if isinstance(node, BNode):
        return "blank node"
    if isinstance(node, URIRef):
        return "IRI"
    return type(node).__name__


def list_cells(g: Graph, head) -> list:
    cells = []
    while head is not None and head != RDF.nil:
        cells.append(head)
        head = g.value(head, RDF.rest)
    return cells


def describe(name: str, text: str, again: str, rows) -> None:
    g = Graph().parse(data=text, format="turtle")
    print(f"{name}")
    terms = sorted({str(t) for triple in g for t in triple if isinstance(t, URIRef) and str(t).startswith(NS)})
    print(f"  IRIs in {NS}: {', '.join(t[len(NS):] for t in terms)}")
    for label, nodes in rows(g):
        kinds = sorted({kind(n) for n in nodes}) or ["absent"]
        print(f"  {label}: {' and '.join(kinds)} ({len(nodes)})")
    genid = [t for triple in g for t in triple if "/.well-known/genid/" in str(t)]
    print(f"  Skolem IRIs: {len(genid)}")
    labels = set(re.findall(r"_:([A-Za-z0-9]+)", text))
    canonical = all(re.fullmatch(r"c14n\d+", x) for x in labels)
    print(f"  blank-node labels written: {len(labels)}, all c14n<N>: {canonical}")
    print(f"  two runs byte-identical: {text == again}")


def owl_rows(g: Graph):
    status = URIRef(NS + "Status")
    enum_lists = [o for p in (OWL.oneOf, OWL.unionOf) for o in g.objects(status, p)]
    size_range = list(g.objects(URIRef(NS + "size"), RDFS.range))
    union_lists = [o for r in size_range for o in g.objects(r, OWL.unionOf)]
    restrictions = list(g.objects(URIRef(NS + "Shelf"), RDFS.subClassOf))
    rule_nodes = list(g.subjects(OWL.intersectionOf, None))
    return [
        ("enum Status value list (owl:oneOf or owl:unionOf)", [c for h in enum_lists for c in list_cells(g, h)]),
        ("slot size range (the union datatype)", size_range),
        ("its owl:unionOf member list", [c for h in union_lists for c in list_cells(g, h)]),
        ("Shelf's rdfs:subClassOf restrictions", restrictions),
        ("rule (owl:intersectionOf nodes)", rule_nodes),
    ]


def shacl_rows(g: Graph):
    shapes = list(g.subjects(RDF.type, SH.NodeShape))
    props = [o for s in shapes for o in g.objects(s, SH.property)]
    in_lists = [o for p in props for o in g.objects(p, SH["in"])]
    or_lists = [o for p in props for o in g.objects(p, SH["or"])]
    or_cells = [c for h in or_lists for c in list_cells(g, h)]
    members = [g.value(c, RDF.first) for c in or_cells]
    rule_nodes = [o for s in shapes for p in (SH["or"], SH["not"], SH.sparql) for o in g.objects(s, p)]
    return [
        ("node shapes", shapes),
        ("property shapes", props),
        ("sh:in list cells", [c for h in in_lists for c in list_cells(g, h)]),
        ("sh:or list cells", or_cells),
        ("sh:or member shapes", members),
        ("rule nodes on the node shape", rule_nodes),
    ]


def main() -> None:
    warnings.simplefilter("ignore")
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "t.yaml"
        path.write_text(SCHEMA)
        describe(
            "gen-owl",
            OwlSchemaGenerator(str(path)).serialize(),
            OwlSchemaGenerator(str(path)).serialize(),
            owl_rows,
        )
        describe(
            "gen-shacl",
            ShaclGenerator(str(path)).serialize(),
            ShaclGenerator(str(path)).serialize(),
            shacl_rows,
        )


if __name__ == "__main__":
    main()
