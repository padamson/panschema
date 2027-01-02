"""Ask LinkML's JSON Schema generator how it defines an enum and refers to it.

Run with `uv run --project conformance conformance/probe_enum_definitions.py`.
This runs `gen-json-schema` over a class with a slot of each shape that can
range on an enum (optional, required, a list, a branch of a union, and a
slot's own range beside a union), then over enums named with a space, in
lower case, and with punctuation, one that no slot uses, one with no
permissible values, and one that shares its name with a class. It prints the
definition each enum gets and the property each slot gets. panschema defines
an enum once in its JSON Schema and OpenAPI outputs and refers to it the same
way (see `enum_def` in `panschema/src/json_schema_writer.rs`).
"""

import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

VALUES = {"permissible_values": {"open": {}, "sealed": {}}}

CASES = {
    "a slot of each shape": {
        "enums": {"Status": {"description": "How far along it is.", **VALUES}},
        "slots": {
            "optional": {"range": "Status"},
            "required": {"range": "Status", "required": True},
            "listed": {"range": "Status", "multivalued": True},
            "branch": {"any_of": [{"range": "Status"}, {"range": "integer"}]},
            "beside": {"range": "Status", "any_of": [{"range": "Status"}, {"range": "integer"}]},
            "patterned": {"range": "Status", "pattern": "^o"},
        },
    },
    "names": {
        "enums": {name: VALUES for name in ["ship status", "my_status", "status", "Rod, long", "rod-bar"]},
        "slots": {
            "spaced": {"range": "ship status", "required": True},
            "underscored": {"range": "my_status", "required": True},
            "lower": {"range": "status", "required": True},
            "comma": {"range": "Rod, long", "required": True},
            "hyphen": {"range": "rod-bar", "required": True},
        },
    },
    "no slot uses it": {"enums": {"Unused": VALUES}, "slots": {}},
    "no permissible values": {
        "enums": {"Empty": {"description": "Filled elsewhere."}},
        "slots": {"held": {"range": "Empty", "required": True}},
    },
    "two enums of one name": {
        "enums": {"ship status": VALUES, "ShipStatus": {"permissible_values": {"lost": {}}}},
        "slots": {"held": {"range": "ship status", "required": True}},
    },
    "a class of the same name": {
        "enums": {"parcel": VALUES},
        "slots": {"held": {"range": "parcel", "required": True}},
    },
}


def schema(case: dict) -> str:
    return json.dumps(
        {
            "id": "https://example.org/t",
            "name": "t",
            "prefixes": {"linkml": "https://w3id.org/linkml/", "ex": "https://example.org/t/"},
            "imports": ["linkml:types"],
            "default_prefix": "ex",
            "default_range": "string",
            "enums": case["enums"],
            "classes": {"Parcel": {"attributes": case["slots"]}},
        }
    )


def main() -> None:
    exe = shutil.which("gen-json-schema", path=str(Path(sys.executable).parent))
    if exe is None:
        sys.exit("gen-json-schema is not installed in this environment")
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "schema.yaml"
        for name, case in CASES.items():
            path.write_text(schema(case))
            r = subprocess.run([exe, str(path)], capture_output=True, text=True)
            print(f"== {name}")
            if r.returncode != 0:
                errors = r.stderr.strip().splitlines()
                print(f"refused: {errors[-1] if errors else r.returncode}")
                continue
            for definition, body in sorted(json.loads(r.stdout)["$defs"].items()):
                if "properties" not in body:
                    print(f"{definition}: {json.dumps(body, sort_keys=True)}")
                    continue
                print(f"{definition}: an object")
                for slot, prop in sorted(body["properties"].items()):
                    prop.pop("description", None)
                    print(f"  {slot}: {json.dumps(prop, sort_keys=True)}")


if __name__ == "__main__":
    main()
