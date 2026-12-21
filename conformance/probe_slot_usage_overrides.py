"""Ask the reference implementation how `slot_usage` restates `ifabsent`, `required`, and `multivalued`.

Run with `uv run --project conformance conformance/probe_slot_usage_overrides.py`.
Each slot is declared once and restated in both directions:

- `shade` declares `ifabsent: string(red)`; `Lamp`'s `slot_usage` gives it
  `string(blue)`, and `Desk`, which declares none on its slot, gets
  `string(green)` from its `slot_usage` alone.
- `name` declares `required: true`; `Draft`'s `slot_usage` states
  `required: false`. `Base`'s `slot_usage` makes the optional `label`
  required and `Child` (is_a Base) states `required: false` again.
- `tags` declares `multivalued: true`; `Single`'s `slot_usage` states
  `multivalued: false`. `Base` makes the single-valued `codes` multivalued
  and `Child` states `multivalued: false` again.
- `stated` declares `required: false` and `multivalued: false`; `Firm`'s
  `slot_usage` states both `true`, so a nearer `true` meets a farther
  stated `false`.

The probe prints what `SchemaView.induced_slot` gives each class, then asks
the validator about records with no `name`, `label`, or `stated`, and with
two `tags`, `codes`, or `stated` (the `Base` one carrying its required
`label`). Last it prints the count constraints `gen-shacl` puts on the
`Base` and `Child` shapes. panschema's `resolve_effective_slots`
(`panschema-model/src/linkml_resolve.rs`), `verify`, and SHACL writer are
checked against this.
"""

import sys
import tempfile
from pathlib import Path

import linkml_runtime
from linkml.generators.shaclgen import ShaclGenerator
from linkml.validator import validate
from linkml_runtime.utils.schemaview import SchemaView
from rdflib import Graph, URIRef
from rdflib.namespace import SH

SCHEMA = """id: https://example.org/o
name: o
prefixes:
  linkml: https://w3id.org/linkml/
  o: https://example.org/o/
imports: [linkml:types]
default_prefix: o
default_range: string
slots:
  id: {identifier: true}
  shade: {ifabsent: string(red)}
  name: {required: true}
  label: {}
  tags: {multivalued: true}
  codes: {}
  stated: {required: false, multivalued: false}
  records: {range: Thing, multivalued: true, inlined_as_list: true}
classes:
  Box:
    tree_root: true
    slots: [id, records]
  Thing:
    slots: [id]
  Lamp:
    is_a: Thing
    slots: [shade]
    slot_usage:
      shade: {ifabsent: string(blue)}
  Desk:
    is_a: Thing
    attributes:
      shade: {}
    slot_usage:
      shade: {ifabsent: string(green)}
  Draft:
    is_a: Thing
    slots: [name]
    slot_usage:
      name: {required: false}
  Single:
    is_a: Thing
    slots: [tags]
    slot_usage:
      tags: {multivalued: false}
  Base:
    is_a: Thing
    slots: [label, codes]
    slot_usage:
      label: {required: true}
      codes: {multivalued: true}
  Child:
    is_a: Base
    slot_usage:
      label: {required: false}
      codes: {multivalued: false}
  Firm:
    is_a: Thing
    slots: [stated]
    slot_usage:
      stated: {required: true, multivalued: true}
"""

INDUCED = (
    ("shade", "Lamp", "ifabsent"),
    ("shade", "Desk", "ifabsent"),
    ("name", "Draft", "required"),
    ("label", "Base", "required"),
    ("label", "Child", "required"),
    ("tags", "Single", "multivalued"),
    ("codes", "Base", "multivalued"),
    ("codes", "Child", "multivalued"),
    ("stated", "Firm", "required"),
    ("stated", "Firm", "multivalued"),
)

RECORDS = (
    ("Draft with no name", {"id": "d", "type": "Draft"}),
    ("Base with no label", {"id": "b", "type": "Base"}),
    ("Child with no label", {"id": "c", "type": "Child"}),
    ("Single with two tags", {"id": "s", "type": "Single", "tags": ["a", "b"]}),
    ("Base with two codes", {"id": "b", "type": "Base", "label": "L", "codes": ["a", "b"]}),
    ("Child with two codes", {"id": "c", "type": "Child", "codes": ["a", "b"]}),
    ("Firm with no stated", {"id": "f", "type": "Firm"}),
    ("Firm with two stated", {"id": "f", "type": "Firm", "stated": ["a", "b"]}),
)

SHAPES = (("Base", "label"), ("Child", "label"), ("Base", "codes"), ("Child", "codes"))


def main() -> None:
    print("linkml-runtime", linkml_runtime.__version__, file=sys.stderr)
    view = SchemaView(SCHEMA)
    for slot, cls, field in INDUCED:
        print(f"induced {cls:6s} {slot:5s} {field}={getattr(view.induced_slot(slot, cls), field)!r}")
    for label, record in RECORDS:
        cls = record.pop("type")
        messages = [r.message for r in validate(record, SCHEMA, cls).results]
        print(f"validate {label:22s} -> {messages or 'valid'}")
    with tempfile.TemporaryDirectory() as tmp:
        schema = Path(tmp) / "schema.yaml"
        schema.write_text(SCHEMA)
        shapes = Graph().parse(data=ShaclGenerator(str(schema)).serialize(), format="turtle")
    for cls, slot in SHAPES:
        shape = URIRef(f"https://example.org/o/{cls}")
        prop = next(
            p
            for p in shapes.objects(shape, SH.property)
            if shapes.value(p, SH.path) == URIRef(f"https://example.org/o/{slot}")
        )
        counts = " ".join(
            f"{name}={shapes.value(prop, term)}"
            for name, term in (("minCount", SH.minCount), ("maxCount", SH.maxCount))
        )
        print(f"gen-shacl {cls:6s} {slot:5s} {counts}")


if __name__ == "__main__":
    main()
