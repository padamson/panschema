"""Ask LinkML what an enum that lists no permissible values holds.

Run with `uv run --project conformance conformance/probe_open_enum.py`.
One class has a slot ranged on an enum with no permissible values. This runs
`linkml-validate` over a string and a number there, then prints what
`gen-owl` declares for the slot and the enum and what `gen-pydantic` makes of
the enum. panschema takes any string at such an enum, states it in RDF as an
IRI, since the slot is an object property, and makes the enum an alias of
`String` in Rust (see `EnumDefinition::is_open` in
`panschema-model/src/linkml.rs`).
"""

import ast
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from rdflib import OWL, RDF, Graph, URIRef

EX = "https://example.org/t/"

SCHEMA = {
    "id": "https://example.org/t",
    "name": "t",
    "prefixes": {"linkml": "https://w3id.org/linkml/", "ex": EX},
    "imports": ["linkml:types"],
    "default_prefix": "ex",
    "default_range": "string",
    "enums": {"Empty": {}},
    "classes": {"Parcel": {"attributes": {"held": {"range": "Empty"}}}},
}


def run(tool: str, *args: str) -> subprocess.CompletedProcess:
    exe = shutil.which(tool, path=str(Path(sys.executable).parent))
    if exe is None:
        sys.exit(f"{tool} is not installed in this environment")
    return subprocess.run([exe, *args], capture_output=True, text=True)


def output(tool: str, *args: str) -> str:
    r = run(tool, *args)
    if r.returncode != 0:
        sys.exit(f"{tool} failed: {r.stderr}")
    return r.stdout


def main() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        schema, data = Path(tmp) / "schema.yaml", Path(tmp) / "data.yaml"
        schema.write_text(json.dumps(SCHEMA))

        print("== linkml-validate")
        for value in ["any thing", 3]:
            data.write_text(json.dumps({"held": value}))
            r = run("linkml-validate", "-s", str(schema), "-C", "Parcel", str(data))
            if r.returncode not in (0, 1):
                sys.exit(f"linkml-validate failed: {r.stderr}")
            print(f"{value!r}: {'accepted' if r.returncode == 0 else 'refused'}")

        print("== gen-owl")
        owl = Graph().parse(data=output("gen-owl", str(schema)), format="turtle")
        held, empty = URIRef(f"{EX}held"), URIRef(f"{EX}Empty")
        print(f"the slot is an object property: {(held, RDF.type, OWL.ObjectProperty) in owl}")
        limits = owl.subjects(OWL.allValuesFrom, empty)
        limited = any((limit, OWL.onProperty, held) in owl for limit in limits)
        print(f"a class limits the slot to the enum: {limited}")
        print(f"the enum is a class: {(empty, RDF.type, OWL.Class) in owl}")

        print("== gen-pydantic")
        for node in ast.parse(output("gen-pydantic", str(schema))).body:
            if isinstance(node, ast.ClassDef) and node.name == "Empty":
                print(f"class Empty({', '.join(map(ast.unparse, node.bases))})")


if __name__ == "__main__":
    main()
