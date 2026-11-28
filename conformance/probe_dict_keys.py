"""Ask the reference implementation how a dict's keys are read.

Run with `uv run --project conformance conformance/probe_dict_keys.py`.
A record holds an identifier-keyed dict of `Bin`s, whose identifier is
a CURIE in one schema, an integer in another, and text in a third. Each
case keys an entry with a YAML string, an integer, a boolean, a float, or
a string spelling a number, and prints `linkml-validate`'s verdict and
the Turtle `linkml-convert` writes; for the text identifier it prints the
JSON the runtime loads, which shows how it spells each key. Two more
give the entry's body an id agreeing with its key or not. panschema reads
an integer key as the string it spells and as the identifier's range
reads it, and refuses a body naming another record (see
`LinkmlLoader::collect_dict_entries` in
`panschema-model/src/instances.rs`).
"""

import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

SCHEMA = """id: https://example.org/t
name: t
prefixes:
  linkml: https://w3id.org/linkml/
  ex: https://example.org/t/
imports: [linkml:types]
default_prefix: ex
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      bins: {range: Bin, multivalued: true, inlined: true}
  Bin:
    attributes:
      id: {identifier: true, range: RANGE}
      label: {}
"""

KEYS = {
    "a string key": "ex:b1",
    "an integer key": "42",
    "a boolean key": "true",
    "a float key": "1.5",
    "a string spelling a number": "'42'",
}

# Entries whose body names the record too, agreeing with the key or not.
BODIES = {
    "a key the body's id agrees with": "bins:\n  ex:b1: {id: ex:b1, label: L}\n",
    "a key the body's id disagrees with": "bins:\n  ex:b1: {id: ex:b2, label: L}\n",
}


def run(tool: str, *args: str) -> str:
    exe = shutil.which(tool, path=str(Path(sys.executable).parent))
    if exe is None:
        sys.exit(f"{tool} is not installed in this environment")
    r = subprocess.run([exe, *args], capture_output=True, text=True)
    errors = r.stderr.strip().splitlines() or ["no output"]
    message = [line.strip() for line in errors if "'message':" in line]
    out = r.stdout.strip() or (message or errors)[-1]
    return out if r.returncode == 0 else f"exit {r.returncode}: {out}"


def triples(turtle: str) -> str:
    """The statements, without the prefix header."""
    lines = [
        line for line in turtle.splitlines() if line.strip() and not line.startswith("@prefix")
    ]
    return "\n".join(f"     {line}" for line in lines)


def main() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        schema = Path(tmp) / "schema.yaml"
        data = Path(tmp) / "data.yaml"
        # A text identifier is a CURIE here, so the runtime can name it in
        # RDF; a bare one has no base to expand against.
        for range_ in ["uriorcurie", "integer"]:
            schema.write_text(SCHEMA.replace("RANGE", range_))
            for case, key in KEYS.items():
                data.write_text(f"bins:\n  {key}: {{label: L}}\n")
                print(f"== {case}, the identifier a {range_}")
                print(f"   validate: {run('linkml-validate', '-s', str(schema), '-C', 'Root', str(data))}")
                print("   convert:")
                print(triples(run("linkml-convert", "-s", str(schema), "-C", "Root", "-t", "ttl", str(data))))
        # A text identifier loaded to JSON, where no IRI is needed, shows how
        # the runtime spells each key.
        schema.write_text(SCHEMA.replace("RANGE", "string"))
        for case, key in KEYS.items():
            data.write_text(f"bins:\n  {key}: {{label: L}}\n")
            loaded = run("linkml-convert", "-s", str(schema), "-C", "Root", "-t", "json", str(data))
            print(f"== {case}, the identifier a string, loaded to JSON")
            print(f"   convert: {' '.join(loaded.split())}")
        schema.write_text(SCHEMA.replace("RANGE", "uriorcurie"))
        for case, body in BODIES.items():
            data.write_text(body)
            print(f"== {case}")
            print(f"   validate: {run('linkml-validate', '-s', str(schema), '-C', 'Root', str(data))}")
            print("   convert:")
            print(triples(run("linkml-convert", "-s", str(schema), "-C", "Root", "-t", "ttl", str(data))))


if __name__ == "__main__":
    main()
