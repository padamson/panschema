"""Ask the reference implementation what a record inlining itself is.

Run with `uv run --project conformance conformance/probe_inlined_self.py`.
A `Parcel` names another parcel inline at `sender`. Each case inlines a
record carrying the holder's own id there (a stub with only the id, and
one restating the holder's fields or contradicting them), one inlines a
different parcel, for contrast, and two more ask about a stub leaving out
a required slot and a dataset container holding a copy of itself. It
prints `linkml-validate`'s verdict and the Turtle `linkml-convert` writes.
panschema keeps the holder's own fields, reads the stub as a reference to
it, and checks the stub where it sits (see `LinkmlLoader::build_record`
in `panschema-model/src/instances.rs`).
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
      parcels: {range: Parcel, multivalued: true, inlined_as_list: true}
  Parcel:
    attributes:
      id: {identifier: true, range: uriorcurie}
      label: {}
      sender: {range: Parcel, inlined: true}
"""

CASES = {
    "a stub of the holder": "{id: ex:p1, label: Outer, sender: {id: ex:p1}}",
    "the holder restated": "{id: ex:p1, label: Outer, sender: {id: ex:p1, label: Outer}}",
    "the holder contradicted": "{id: ex:p1, label: Outer, sender: {id: ex:p1, label: Inner}}",
    "the holder contradicted by a copy holding another": (
        "{id: ex:p1, label: Outer, sender: {id: ex:p1, label: Inner, sender: {id: ex:p2}}}"
    ),
    "another parcel": "{id: ex:p1, label: Outer, sender: {id: ex:p2, label: Other}}",
}


# The same parcels with `label` required, for a stub that leaves it out.
REQUIRED = SCHEMA.replace("      label: {}", "      label: {required: true}")

# A container that is a record, holding a copy of itself.
ROOTED = """id: https://example.org/t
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
      id: {identifier: true, range: uriorcurie}
      label: {}
      roots: {range: Root, multivalued: true, inlined_as_list: true}
"""

MORE = {
    "a stub of a holder whose class requires its label": (
        REQUIRED,
        "parcels:\n  - {id: ex:p1, label: Outer, sender: {id: ex:p1}}\n",
    ),
    "a container holding a stub of itself": (ROOTED, "id: ex:r1\nlabel: Top\nroots:\n  - {id: ex:r1}\n"),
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
        schema.write_text(SCHEMA)
        data = Path(tmp) / "data.yaml"
        cases = [(case, SCHEMA, f"parcels:\n  - {record}\n") for case, record in CASES.items()]
        cases += [(case, text, body) for case, (text, body) in MORE.items()]
        for case, text, body in cases:
            schema.write_text(text)
            data.write_text(body)
            print(f"== {case}")
            print(f"   validate: {run('linkml-validate', '-s', str(schema), '-C', 'Root', str(data))}")
            print("   convert:")
            print(triples(run("linkml-convert", "-s", str(schema), "-C", "Root", "-t", "ttl", str(data))))


if __name__ == "__main__":
    main()
