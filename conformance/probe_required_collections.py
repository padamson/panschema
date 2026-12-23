"""Ask LinkML what a required list or dict accepts, and how its generators type one.

Run with `uv run --project conformance conformance/probe_required_collections.py`.
A `Parcel` record carries four required collections (a list of strings, a
list of references, a list of inlined records, and a dict of records keyed
by identifier) and one optional list beside them. Three more lists ask what
makes a list required: `pairs` has a `minimum_cardinality` and no
`required`, `waived` is `required` with `minimum_cardinality: 0`, and
`preset` is `required` with an `ifabsent`. Each case leaves one slot out,
sets it to `null`, sets it empty, or fills every slot, and prints
`linkml-validate`'s verdict and what `linkml-convert` loads for that slot.
Then it prints the field each slot becomes in `gen-pydantic` and in
`gen-rust`.

It is the evidence behind the generated Rust refusing a `required` list or
dict that is left out or set to `null`, giving it no serde default and a
`new()` parameter, while one that is not `required` reads both as empty,
whatever its `minimum_cardinality` (`render_class`, `render_constructor`,
and `must_be_present` in `panschema/src/rust_writer.rs`). It also backs a
required list that declares `ifabsent` taking its default when it is left
out and refusing a `null`, as the runtime does.
"""

import json
import re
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
      depots: {range: Depot, multivalued: true, inlined_as_list: true}
  Parcel:
    attributes:
      id: {identifier: true}
      tags: {multivalued: true, required: true}
      stops: {range: Depot, multivalued: true, required: true}
      items: {range: Item, multivalued: true, inlined_as_list: true, required: true}
      bins: {range: Bin, multivalued: true, inlined: true, required: true}
      notes: {multivalued: true}
      pairs: {multivalued: true, minimum_cardinality: 2}
      waived: {multivalued: true, required: true, minimum_cardinality: 0}
      preset: {multivalued: true, required: true, ifabsent: string(x)}
  Depot:
    attributes:
      id: {identifier: true}
  Item:
    attributes:
      label: {}
  Bin:
    attributes:
      id: {identifier: true}
      label: {}
"""

FILLED = {
    "tags": "[a]",
    "stops": "[d1]",
    "items": "[{label: L}]",
    "bins": "{b1: {label: B}}",
    "notes": "[n]",
    "pairs": "[a, b]",
    "waived": "[a]",
    "preset": "[a]",
}
COLLECTIONS = rf"(?:{'|'.join(FILLED)})"

# Each case is the slot it varies (None when it varies none) and the record's values.
CASES = {}
for slot in FILLED:
    CASES[f"{slot} left out"] = (slot, {k: v for k, v in FILLED.items() if k != slot})
    CASES[f"{slot} set to null"] = (slot, {**FILLED, slot: "null"})
    CASES[f"{slot} empty"] = (slot, {**FILLED, slot: "{}" if slot == "bins" else "[]"})
CASES["every collection filled"] = (None, FILLED)


def tool(name: str) -> str:
    exe = shutil.which(name, path=str(Path(sys.executable).parent))
    if exe is None:
        sys.exit(f"{name} is not installed in this environment")
    return exe


def last_line(r: subprocess.CompletedProcess) -> str:
    return (r.stdout.strip() or r.stderr.strip() or "no output").splitlines()[-1]


def validate(schema: Path, data: Path) -> str:
    r = subprocess.run([tool("linkml-validate"), "-s", str(schema), "-C", "Root", str(data)], capture_output=True, text=True)
    lines = (r.stdout + r.stderr).splitlines()
    errors = sorted(line.split("] ", 2)[-1] for line in lines if line.startswith("[ERROR]"))
    return "; ".join(errors) if errors else last_line(r)


def convert(schema: Path, data: Path, slot: str | None) -> str:
    """Whether the record loads, and what the runtime holds for `slot` once it has."""
    r = subprocess.run(
        [tool("linkml-convert"), "-s", str(schema), "-C", "Root", "-t", "json", str(data)], capture_output=True, text=True
    )
    if r.returncode != 0:
        return f"exit {r.returncode}: {last_line(r)}"
    if slot is None:
        return "loads"
    parcel = json.loads(r.stdout)["parcels"][0]
    return f"loads with {slot}: {json.dumps(parcel[slot])}" if slot in parcel else f"loads without {slot}"


def generate(generator: str, schema: Path) -> subprocess.CompletedProcess:
    if generator != "gen-rust":
        return subprocess.run([tool(generator), str(schema)], capture_output=True, text=True)
    out = schema.with_suffix(".rs")
    r = subprocess.run([tool(generator), "-m", "file", "-o", str(out), str(schema)], capture_output=True, text=True)
    if r.returncode == 0:
        r.stdout = out.read_text()
    return r


def class_body(generator: str, schema: Path, class_header: str) -> str:
    r = generate(generator, schema)
    if r.returncode != 0:
        return f"exit {r.returncode}: {last_line(r)}"
    lines = r.stdout.splitlines()
    start = next(i for i, line in enumerate(lines) if re.match(class_header, line))
    end = next((i for i in range(start + 1, len(lines)) if re.match(r"^\S", lines[i])), len(lines))
    return "\n".join(lines[start + 1 : end])


def pydantic_fields(schema: Path) -> list[str]:
    body = class_body("gen-pydantic", schema, r"^class Parcel\(")
    return [line.strip() for line in body.splitlines() if re.match(rf"^\s*{COLLECTIONS}:", line)] or [body]


def rust_fields(schema: Path) -> list[str]:
    """Each collection field of the generated `Parcel`, its attributes folded onto one line."""
    body = class_body("gen-rust", schema, r"^pub struct Parcel\b")
    declared = re.finditer(rf"((?:#\[[^\]]*\]\s*)*)pub ({COLLECTIONS}): ([^\n]+?),?$", body, re.S | re.M)
    return [" ".join(f"{m.group(1)}pub {m.group(2)}: {m.group(3)}".split()) for m in declared] or [body]


def main() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        schema = Path(tmp) / "schema.yaml"
        schema.write_text(SCHEMA)
        data = Path(tmp) / "data.yaml"
        for case, (slot, values) in CASES.items():
            body = ", ".join(f"{k}: {v}" for k, v in values.items())
            data.write_text(f"depots:\n  - {{id: d1}}\nparcels:\n  - {{id: p1, {body}}}\n")
            print(f"== {case}")
            print(f"   validate: {validate(schema, data)}")
            print(f"   convert: {convert(schema, data, slot)}")
        print("== gen-pydantic Parcel fields")
        for line in pydantic_fields(schema):
            print(f"   {line}")
        print("== gen-rust Parcel fields")
        for line in rust_fields(schema):
            print(f"   {line}")


if __name__ == "__main__":
    main()
