"""Ask the reference implementation what OWL says of a slot mapped to a term it does not mint.

Run with `uv run --project conformance conformance/probe_foreign_slot_uris.py`.
A main schema imports `lib`. Each declares a native slot, one whose `slot_uri`
is a term from another vocabulary (`dcterms:`), and one whose `slot_uri`
renames it inside the schema's own namespace; main also has an attribute
mapped to `schema:name`. For each slot the probe prints the IRI LinkML
mints for it (`definition_uri`, `SchemaView.get_uri(native=True)`), the IRI
it declares (`get_uri()`), what `gen-owl` says of each IRI with its default
native URIs and with `--no-use-native-uris`, and the predicate `gen-shacl`
and `linkml-convert` use for its values. It is the evidence behind which
slots panschema's OWL writer (`panschema/src/rdf_serializers.rs`) declares
by type alone, and behind the import loader pinning a slot's native IRI
(`panschema-model/src/linkml_resolve.rs`) rather than its `slot_uri`.
"""

import subprocess
import sys
import tempfile
import warnings
from pathlib import Path

from linkml.generators.owlgen import OwlSchemaGenerator
from linkml.generators.shaclgen import ShaclGenerator
from linkml_runtime.utils.schemaview import SchemaView
from rdflib import Graph, URIRef
from rdflib.namespace import OWL, RDF, RDFS, SH

FILES = {
    "main.yaml": """
id: https://example.org/main
name: main
prefixes:
  linkml: https://w3id.org/linkml/
  main: https://example.org/main/
  dcterms: http://purl.org/dc/terms/
  schema: http://schema.org/
default_prefix: main
default_range: string
imports: [linkml:types, lib]
classes:
  Item:
    slots: [id, plain, title, extent, renamed, count, creator, tally]
    attributes:
      name: {slot_uri: schema:name}
slots:
  id: {identifier: true}
  plain: {}
  title: {slot_uri: dcterms:title}
  extent: {slot_uri: dcterms:extent, range: integer}
  renamed: {slot_uri: main:labelText}
""",
    "lib.yaml": """
id: https://example.org/lib
name: lib
prefixes:
  linkml: https://w3id.org/linkml/
  lib: https://example.org/lib/
  dcterms: http://purl.org/dc/terms/
default_prefix: lib
default_range: string
imports: [linkml:types]
slots:
  count: {range: integer}
  creator: {slot_uri: dcterms:creator}
  tally: {range: integer, slot_uri: lib:tallyOf}
""",
}

DATA = """
id: main:i1
plain: p
title: t
extent: 5
renamed: r
count: 3
creator: c
tally: 4
name: n
"""

SLOTS = ["plain", "title", "extent", "renamed", "name", "count", "creator", "tally"]
PREFIXES = {
    "https://example.org/main/": "main:",
    "https://example.org/lib/": "lib:",
    "http://purl.org/dc/terms/": "dcterms:",
    "http://schema.org/": "schema:",
    str(OWL): "owl:",
    str(RDFS): "rdfs:",
    "http://www.w3.org/2001/XMLSchema#": "xsd:",
}


def name(term) -> str:
    text = str(term)
    for ns, prefix in PREFIXES.items():
        if text.startswith(ns):
            return prefix + text[len(ns) :]
    return text


def said(g: Graph, iri: str) -> str:
    """What a graph states of `iri` as a property: its types, domain, range, and whether it has a label."""
    subject = URIRef(iri)
    kinds = sorted(name(k) for k in g.objects(subject, RDF.type))
    if not kinds:
        return "undeclared"
    domains = sorted(name(d) for d in g.objects(subject, RDFS.domain))
    ranges = sorted(name(r) for r in g.objects(subject, RDFS.range))
    label = "label" if (subject, RDFS.label, None) in g else "no label"
    return f"{', '.join(kinds)}; domain {', '.join(domains) or 'none'}; range {', '.join(ranges) or 'none'}; {label}"


def main() -> None:
    warnings.simplefilter("ignore")
    with tempfile.TemporaryDirectory() as tmp:
        for file, text in FILES.items():
            (Path(tmp) / file).write_text(text)
        schema = Path(tmp) / "main.yaml"
        view = SchemaView(str(schema))
        native = Graph().parse(data=OwlSchemaGenerator(str(schema)).serialize(), format="turtle")
        declared = Graph().parse(
            data=OwlSchemaGenerator(str(schema), use_native_uris=False).serialize(), format="turtle"
        )
        shapes = Graph().parse(data=ShaclGenerator(str(schema)).serialize(), format="turtle")
        data = Path(tmp) / "d.yaml"
        data.write_text(DATA)
        out = Path(tmp) / "d.ttl"
        done = subprocess.run(
            [str(Path(sys.executable).parent / "linkml-convert"), "-s", str(schema), "-C", "Item", "-t", "ttl", "-o", str(out), str(data)],
            capture_output=True,
            text=True,
        )
        records = Graph().parse(out, format="turtle") if done.returncode == 0 else None
        rows = []
        for slot in SLOTS:
            element = view.induced_slot(slot, "Item")
            native_iri = view.get_uri(slot, expand=True, native=True) if slot in view.all_slots() else None
            declared_iri = view.get_uri(slot, expand=True) if slot in view.all_slots() else None
            rows.append((slot, element, native_iri, declared_iri))

    print("each slot: definition_uri; get_uri(native=True); get_uri(); slot_uri on the induced slot")
    for slot, element, native_iri, declared_iri in rows:
        print(
            f"  {slot}: {element.definition_uri or 'none'}; {name(native_iri) if native_iri else 'n/a'};"
            f" {name(declared_iri) if declared_iri else 'n/a'}; {element.slot_uri or 'none'}"
        )
    for label, g in (("gen-owl", native), ("gen-owl --no-use-native-uris", declared)):
        print(f"{label}: each IRI a slot has")
        for slot, element, native_iri, declared_iri in rows:
            iris = sorted({i for i in (native_iri, declared_iri, view_slot_uri(element)) if i})
            for iri in iris:
                print(f"  {slot} at {name(iri)}: {said(g, iri)}")
    print("gen-shacl: the sh:path of each property shape on Item")
    paths = sorted(name(p) for p in shapes.objects(None, SH.path))
    print(f"  {', '.join(paths)}")
    print("linkml-convert: the predicates on the record")
    if records is None:
        print(f"  refused: {done.stderr.strip().splitlines()[-1]}")
    else:
        predicates = sorted({name(p) for p in records.predicates() if p != RDF.type})
        print(f"  {', '.join(predicates)}")


def view_slot_uri(element) -> str | None:
    """The slot's `slot_uri`, expanded against the probe's prefixes, or None."""
    uri = element.slot_uri
    if not uri:
        return None
    if "://" in uri:
        return uri
    prefix, _, local = uri.partition(":")
    for ns, short in PREFIXES.items():
        if short == prefix + ":":
            return ns + local
    return uri


if __name__ == "__main__":
    main()
