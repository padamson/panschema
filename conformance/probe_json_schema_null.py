"""Ask LinkML's JSON Schema generator how it lets an optional slot be null.

Run with `uv run --project conformance conformance/probe_json_schema_null.py`.
A slot that is not required may be set to `null` in LinkML data, which
reads as absent. This runs `gen-json-schema` over one class whose slots
cover the shapes panschema writes (text, a number, an enum, a reference,
an inlined record, a union of classes, a list, a list of records, a dict
of records whose class requires nothing but its key, one whose class
requires one slot more, and one whose class requires two, a type
designator, and a required slot of each kind), and
prints each property's schema, with the definition a dict entry's body
takes. panschema's JSON Schema writer lets the same optional slots be
null (see `panschema/src/json_schema_writer.rs`).
"""

import json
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
enums:
  Status:
    permissible_values:
      open: {}
      sealed: {}
classes:
  Root:
    tree_root: true
    attributes:
      parcels: {range: Parcel, multivalued: true, inlined_as_list: true}
  Parcel:
    attributes:
      id: {identifier: true}
      label: {}
      weight: {range: integer}
      status: {range: Status}
      sender: {range: Parcel}
      size: {range: Size, inlined: true}
      holder: {any_of: [{range: Person}, {range: Org}]}
      tags: {multivalued: true}
      stamps: {range: Size, multivalued: true, inlined_as_list: true}
      bins: {range: Bin, multivalued: true, inlined: true}
      lockers: {range: Locker, multivalued: true, inlined: true}
      vaults: {range: Vault, multivalued: true, inlined: true}
      code: {required: true}
      kinds: {multivalued: true, required: true}
      wrap: {range: Size, inlined: true, required: true}
      kind: {designates_type: true}
  Size:
    attributes:
      width: {range: integer}
  Bin:
    attributes:
      id: {identifier: true}
  Locker:
    attributes:
      id: {identifier: true}
      code: {required: true}
  Vault:
    attributes:
      id: {identifier: true}
      code: {required: true}
      owner: {required: true}
  Person:
    attributes:
      id: {identifier: true}
  Org:
    attributes:
      id: {identifier: true}
"""


def main() -> None:
    exe = shutil.which("gen-json-schema", path=str(Path(sys.executable).parent))
    if exe is None:
        sys.exit("gen-json-schema is not installed in this environment")
    with tempfile.TemporaryDirectory() as tmp:
        schema = Path(tmp) / "schema.yaml"
        schema.write_text(SCHEMA)
        r = subprocess.run([exe, str(schema)], capture_output=True, text=True)
        if r.returncode != 0:
            errors = r.stderr.strip().splitlines()
            sys.exit(errors[-1] if errors else f"gen-json-schema exited {r.returncode}")
        defs = json.loads(r.stdout)["$defs"]
        for definition in ["Parcel", "Bin__identifier_optional"]:
            found = defs[definition]
            print(f"== {definition}")
            print(f"required: {sorted(found.get('required', []))}")
            for name, prop in sorted(found["properties"].items()):
                prop.pop("description", None)
                print(f"{name}: {json.dumps(prop, sort_keys=True)}")


if __name__ == "__main__":
    main()
