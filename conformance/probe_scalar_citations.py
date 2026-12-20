"""Ask the reference implementation which scalars cite a record.

Run with `uv run --project conformance conformance/probe_scalar_citations.py`.
`Bin` and `Box` name their records by an integer identifier, `Shelf` by a
string one; `Can` has only an integer `key`, `Tag` only a string one,
and `Note` neither. One set of slots, shared
by the `tree_root` container `Store` and its records of `Holder`, holds
references to them, singly and in lists, or holds `Bin` and `Shelf`
records inline. Each case sets one value, once on the container and once
on a holder, and prints `linkml-validate`'s verdict: a bare and a quoted
integer, an integer written as a float, a number with a fractional part, one past the largest signed
64-bit integer, a scalar at a slot that holds its records inline (a number and an id in
a list, an id in a dict, a number and an id at a single record, and a
number and a string at a class with only a key), and an integer at
a union of a string- and an integer-identified class (singly, in a list,
and inlined, in a list and alone, an id beside each), or of two
integer-identified ones, and an id or a record at a union of `Shelf` and
`Note`, alone and inlined in a list. panschema reads a scalar at a slot ranged on
classes through one rule, on the container and on a record
(`LinkmlLoader::citation` in `panschema-model/src/instances.rs`), and
`verify` checks the value citing the record
(`panschema-model/src/validate.rs`).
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
slots:
  bin: {range: Bin}
  bins: {range: Bin, multivalued: true}
  stock: {range: Bin, multivalued: true, inlined_as_list: true}
  racks: {range: Shelf, multivalued: true, inlined_as_list: true}
  dshelves: {range: Shelf, multivalued: true, inlined: true}
  one: {range: Bin, inlined: true}
  sone: {range: Shelf, inlined: true}
  tag: {range: Tag}
  can: {range: Can}
  mix: {any_of: [{range: Shelf}, {range: Bin}]}
  mixes: {multivalued: true, any_of: [{range: Shelf}, {range: Bin}]}
  mixstock: {multivalued: true, inlined_as_list: true, any_of: [{range: Shelf}, {range: Bin}]}
  mixone: {inlined: true, any_of: [{range: Shelf}, {range: Bin}]}
  pick: {any_of: [{range: Bin}, {range: Box}]}
  loose: {any_of: [{range: Shelf}, {range: Note}]}
  looses: {multivalued: true, inlined_as_list: true, any_of: [{range: Shelf}, {range: Note}]}
classes:
  Bin:
    attributes:
      number: {identifier: true, range: integer}
  Box:
    attributes:
      code: {identifier: true, range: integer}
  Shelf:
    attributes:
      id: {identifier: true}
  Can:
    attributes:
      k: {key: true, range: integer}
  Tag:
    attributes:
      label: {key: true}
  Note:
    attributes:
      text: {}
  Holder:
    attributes:
      id: {identifier: true}
    slots: [bin, bins, stock, racks, dshelves, one, sone, can, tag, mix, mixes, mixstock, mixone, pick, loose, looses]
  Store:
    tree_root: true
    attributes:
      bin_records: {range: Bin, multivalued: true, inlined_as_list: true}
      box_records: {range: Box, multivalued: true, inlined_as_list: true}
      shelf_records: {range: Shelf, multivalued: true, inlined_as_list: true}
      holders: {range: Holder, multivalued: true, inlined_as_list: true}
      tag_records: {range: Tag, multivalued: true, inlined_as_list: true}
    slots: [bin, bins, stock, racks, dshelves, one, sone, can, tag, mix, mixes, mixstock, mixone, pick, loose, looses]
"""

BASE = (
    "bin_records:\n  - number: 42\n  - number: 9223372036854775808\n"
    "box_records:\n  - code: 7\n"
    "tag_records:\n  - label: t1\n"
    "shelf_records:\n  - id: s1\n"
)

# Each value, set at the slot it names.
CASES = {
    "an integer at a reference": "bin: 42",
    "a quoted integer at a reference": "bin: '42'",
    "an integer written as a float at a reference": "bin: 42.0",
    "an integer written as a float at a list of references": "bins: [42.0]",
    "a number with a fractional part at a reference": "bin: 42.5",
    "an integer past the largest signed 64-bit one at a reference": "bin: 9223372036854775808",
    "an integer at an inlined list": "stock: [42]",
    "an id at an inlined list": "racks: [s1]",
    "an id at an inlined dict": "dshelves: [s1]",
    "an integer at an inlined single record": "one: 42",
    "an id at an inlined single record": "sone: s1",
    "an integer at a class with only a key": "can: 5",
    "a string at a class with only a key": "tag: t1",
    "an integer at a union of a string- and an integer-identified class": "mix: 42",
    "an id and an integer at a list of that union": "mixes: [s1, 42]",
    "an integer at an inlined list of that union": "mixstock: [42]",
    "an id at an inlined list of that union": "mixstock: [s1]",
    "a record at an inlined list of that union": "mixstock: [{id: s9}]",
    "a boolean at an inlined list of that union": "mixstock: [true]",
    "an id at an inlined single record of that union": "mixone: s1",
    "an integer at an inlined single record of that union": "mixone: 42",
    "a boolean at an inlined single record of that union": "mixone: true",
    "an integer at a union of two integer-identified classes": "pick: 7",
    "a quoted integer at a union of two integer-identified classes": "pick: '7'",
    "an id at a union of an identified and an identifierless class": "loose: s1",
    "an id at an inlined list of the union with an identifierless class": "looses: [s1]",
    "a record of the identifierless class at an inlined list of the union with it": "looses: [{text: hi}]",
}


def run(tool: str, *args: str) -> str:
    exe = shutil.which(tool, path=str(Path(sys.executable).parent))
    if exe is None:
        sys.exit(f"{tool} is not installed in this environment")
    r = subprocess.run([exe, *args], capture_output=True, text=True)
    out = (r.stdout.strip() or r.stderr.strip() or "no output").splitlines()
    return " | ".join(out) if r.returncode == 0 else f"exit {r.returncode}: {' | '.join(out)}"


def main() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        schema = Path(tmp) / "schema.yaml"
        data = Path(tmp) / "data.yaml"
        schema.write_text(SCHEMA)
        for case, field in CASES.items():
            for where, text in (
                ("on the container", f"{BASE}{field}\n"),
                ("on a holder", f"{BASE}holders:\n  - id: h1\n    {field}\n"),
            ):
                data.write_text(text)
                verdict = run("linkml-validate", "-s", str(schema), "-C", "Store", str(data))
                print(f"== {case}, {where}")
                print(f"   validate: {verdict}")


if __name__ == "__main__":
    main()
