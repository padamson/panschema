"""Ask the reference implementation whether `slot_usage` narrows a value range.

Run with `uv run --project conformance conformance/probe_slot_usage_value_range.py`.
A shared integer slot declares `minimum_value: 1`; one class's `slot_usage`
adds `maximum_value: 3` and another's raises the minimum to 2. Two more try
to widen the range: one lowers the minimum to 0, and a subclass raises its
parent's maximum to 5. The probe prints the range `SchemaView.induced_slot`
gives each class, then asks the validator about each class's values 4, 1,
and 0. panschema's
`resolve_effective_slots` (`panschema-model/src/linkml_resolve.rs`) and
`verify` are checked against this.
"""

import sys

import linkml_runtime
from linkml.validator import validate
from linkml_runtime.utils.schemaview import SchemaView

SCHEMA = """id: https://example.org/v
name: v
prefixes:
  linkml: https://w3id.org/linkml/
  v: https://example.org/v/
imports: [linkml:types]
default_prefix: v
default_range: string
slots:
  id: {identifier: true}
  capacity: {range: integer, minimum_value: 1}
  bins: {range: Bin, multivalued: true, inlined_as_list: true}
  drawers: {range: Drawer, multivalued: true, inlined_as_list: true}
  crates: {range: Crate, multivalued: true, inlined_as_list: true}
  trays: {range: Tray, multivalued: true, inlined_as_list: true}
classes:
  Shelf:
    tree_root: true
    slots: [id, capacity, bins, drawers, crates, trays]
  Bin:
    slots: [id, capacity]
    slot_usage:
      capacity: {maximum_value: 3}
  Drawer:
    slots: [id, capacity]
    slot_usage:
      capacity: {minimum_value: 2}
  Crate:
    slots: [id, capacity]
    slot_usage:
      capacity: {minimum_value: 0}
  Tray:
    is_a: Bin
    slot_usage:
      capacity: {maximum_value: 5}
"""


def main() -> None:
    print("linkml-runtime", linkml_runtime.__version__, file=sys.stderr)
    view = SchemaView(SCHEMA)
    for cls in ("Shelf", "Bin", "Drawer", "Crate", "Tray"):
        slot = view.induced_slot("capacity", cls)
        print(f"induced {cls:6s} minimum_value={slot.minimum_value} maximum_value={slot.maximum_value}")
    cases = {
        "Shelf": lambda n: {"id": "s", "capacity": n},
        "Bin": lambda n: {"id": "s", "bins": [{"id": "b", "capacity": n}]},
        "Drawer": lambda n: {"id": "s", "drawers": [{"id": "d", "capacity": n}]},
        "Crate": lambda n: {"id": "s", "crates": [{"id": "c", "capacity": n}]},
        "Tray": lambda n: {"id": "s", "trays": [{"id": "t", "capacity": n}]},
    }
    for cls, data in cases.items():
        for n in (4, 1, 0):
            messages = [r.message for r in validate(data(n), SCHEMA, "Shelf").results]
            print(f"validate {cls:6s} capacity={n} -> {messages or 'valid'}")


if __name__ == "__main__":
    main()
