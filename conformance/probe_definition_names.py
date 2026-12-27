"""Ask LinkML's JSON Schema generator what it names each class's definition.

Run with `uv run --project conformance conformance/probe_definition_names.py`.
This runs `gen-json-schema` over classes named with a space, underscores,
in lower case, and with punctuation, and over a pair whose names differ
only in spelling. It prints each class beside the names of the definitions
that schema gets, and the references a slot ranged on the class carries.
panschema names the definitions of its JSON Schema and the components of
its OpenAPI output the same way, and refuses the pair (see
`check_def_names` in `panschema/src/json_schema_writer.rs`).
"""

import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

CASES = [
    ["named thing"],
    ["my_item"],
    ["item"],
    ["NamedThing"],
    ["Rod, long"],
    ["rod-bar"],
    ["Rod/Bar"],
    ["rod (long)"],
    ["named thing", "NamedThing"],
]


def schema(names: list[str]) -> str:
    classes = {
        "Holder": {
            "attributes": {
                "one": {"range": names[0], "inlined": True},
                "keyed": {"range": names[0], "inlined": True, "multivalued": True},
            }
        }
    }
    for name in names:
        classes[name] = {"attributes": {"id": {"identifier": True}}}
    return json.dumps(
        {
            "id": "https://example.org/t",
            "name": "t",
            "prefixes": {"linkml": "https://w3id.org/linkml/", "ex": "https://example.org/t/"},
            "imports": ["linkml:types"],
            "default_prefix": "ex",
            "default_range": "string",
            "classes": classes,
        }
    )


def main() -> None:
    exe = shutil.which("gen-json-schema", path=str(Path(sys.executable).parent))
    if exe is None:
        sys.exit("gen-json-schema is not installed in this environment")
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "schema.yaml"
        for names in CASES:
            path.write_text(schema(names))
            r = subprocess.run([exe, str(path)], capture_output=True, text=True)
            if r.returncode != 0:
                errors = r.stderr.strip().splitlines()
                sys.exit(errors[-1] if errors else f"gen-json-schema exited {r.returncode}")
            defs = json.loads(r.stdout)["$defs"]
            holder = json.dumps(defs.pop("Holder"))
            print(f"== {' and '.join(repr(name) for name in names)}")
            print(f"definitions: {sorted(defs)}")
            print(f"references: {sorted(set(re.findall(r'#/[^\"]+', holder)))}")


if __name__ == "__main__":
    main()
