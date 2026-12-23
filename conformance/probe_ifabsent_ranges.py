"""Ask LinkML what decides a defaulted slot's type and value: its `range` or its `ifabsent` form.

Run with `uv run --project conformance conformance/probe_ifabsent_ranges.py`.
Each case is one slot, a range and an `ifabsent` whose form may name another
type, in a schema of its own, since the generators refuse the whole schema
over one default they cannot read. For each it prints the field `gen-pydantic`
writes, and the value the generated dataclasses and the generated pydantic
model hold for a record that leaves the slot out.

It is the evidence behind panschema reading the `ifabsent` text as a value of
the slot's range, whatever the form is called (`slot_default` in
`panschema-model/src/defaults.rs`), in the generated Rust and the HTML docs.
"""

import logging
import re
import tempfile
from pathlib import Path

from linkml.generators.pydanticgen import PydanticGenerator
from linkml.generators.pythongen import PythonGenerator

SCHEMA = """id: https://example.org/t
name: t
prefixes:
  linkml: https://w3id.org/linkml/
  ex: https://example.org/t/
imports: [linkml:types]
default_prefix: ex
default_range: string
types:
  Score: {{typeof: integer}}
enums:
  Stage:
    permissible_values:
      planned: {{}}
      placed: {{}}
classes:
  Depot:
    attributes:
      id: {{identifier: true}}
  Parcel:
    attributes:
      id: {{identifier: true}}
      held: {{{slot}}}
"""

# Each case is the slot's YAML body.
CASES = {
    "float, int form": "range: float, ifabsent: int(3)",
    "float, float form": "range: float, ifabsent: float(2.5)",
    "float, bare": "range: float, ifabsent: '2.5'",
    "float, exponent": "range: float, ifabsent: float(1e3)",
    "float, not a number": "range: float, ifabsent: float(big)",
    "double, int form": "range: double, ifabsent: int(3)",
    "integer, int form": "range: integer, ifabsent: int(-7)",
    "integer, string form": "range: integer, ifabsent: string(7)",
    "integer, bare": "range: integer, ifabsent: '7'",
    "integer, whole float": "range: integer, ifabsent: float(3.0)",
    "integer, fraction": "range: integer, ifabsent: float(2.5)",
    "integer, exponent": "range: integer, ifabsent: float(1e3)",
    "integer, word": "range: integer, ifabsent: string(big)",
    "string, bare true": "range: string, ifabsent: 'true'",
    "string, bare word": "range: string, ifabsent: plain",
    "string, string form": "range: string, ifabsent: string(plain)",
    "string, quoted": "range: string, ifabsent: 'string(\"plain\")'",
    "string, single quotes": "range: string, ifabsent: \"string('plain')\"",
    "string, quoted with no form": "range: string, ifabsent: '\"plain\"'",
    "string, one quote": "range: string, ifabsent: 'string(\"a)'",
    "string, quote inside": "range: string, ifabsent: 'string(a\"b)'",
    "string, parentheses alone": "range: string, ifabsent: (a)",
    "string, parentheses after text": "range: string, ifabsent: see (a)",
    "string, two forms": "range: string, ifabsent: f(x) and g(y)",
    "string, form in a form": "range: string, ifabsent: string(a(b))",
    "string, two quoted": "range: string, ifabsent: '\"a\" or \"b\"'",
    "string, empty": "range: string, ifabsent: string()",
    "string, int form": "range: string, ifabsent: int(5)",
    "string, no range": "ifabsent: int(5)",
    "string, class_curie": "range: string, ifabsent: class_curie",
    "string, default_range": "range: string, ifabsent: default_range",
    "string, bnode": "range: string, ifabsent: bnode",
    "string, bnode in a form": "range: string, ifabsent: string(bnode)",
    "string, empty expression": "range: string, ifabsent: ''",
    "boolean, bare": "range: boolean, ifabsent: 'True'",
    "boolean, boolean form": "range: boolean, ifabsent: boolean(false)",
    "boolean, string form": "range: boolean, ifabsent: string(true)",
    "boolean, int form": "range: boolean, ifabsent: int(1)",
    "decimal, int form": "range: decimal, ifabsent: int(2)",
    "decimal, decimal form": "range: decimal, ifabsent: decimal(1.5)",
    "date, date form": "range: date, ifabsent: date(2020-01-02)",
    "date, string form": "range: date, ifabsent: string(2020-01-02)",
    "datetime, datetime form": "range: datetime, ifabsent: 'datetime(2020-01-02T03:04:05Z)'",
    "datetime, offset": "range: datetime, ifabsent: 'datetime(2020-01-02T03:04:05+02:00)'",
    "time, time form": "range: time, ifabsent: 'time(03:04:05)'",
    "date, not a date": "range: date, ifabsent: date(soon)",
    "date, no such day": "range: date, ifabsent: date(2020-02-30)",
    "date, year zero": "range: date, ifabsent: date(0000-01-01)",
    "time, hour 24": "range: time, ifabsent: 'time(24:00:00)'",
    "datetime, hour 24": "range: datetime, ifabsent: 'datetime(2020-01-02T24:00:00)'",
    "enum, empty": "range: Stage, ifabsent: string()",
    "date, zone": "range: date, ifabsent: date(2020-01-02Z)",
    "date or datetime, date": "range: date_or_datetime, ifabsent: date(2020-01-02)",
    "date or datetime, datetime": "range: date_or_datetime, ifabsent: 'datetime(2020-01-02T03:04:05Z)'",
    "date or datetime, neither": "range: date_or_datetime, ifabsent: string(soon)",
    "uri, uri form": "range: uri, ifabsent: 'uri(https://example.org/a)'",
    "uri, string form": "range: uri, ifabsent: 'string(https://example.org/a)'",
    "curie, curie form": "range: curie, ifabsent: 'curie(ex:a)'",
    "custom type, int form": "range: Score, ifabsent: int(3)",
    "custom type, string form": "range: Score, ifabsent: string(3)",
    "enum, enum form": "range: Stage, ifabsent: Stage(planned)",
    "enum, bare": "range: Stage, ifabsent: planned",
    "enum, string form": "range: Stage, ifabsent: string(planned)",
    "enum, another name": "range: Stage, ifabsent: Phase(planned)",
    "enum, unknown value": "range: Stage, ifabsent: string(shipped)",
    "reference": "range: Depot, ifabsent: string(d1)",
    "union with a range": "range: string, any_of: [{range: string}, {range: integer}], ifabsent: int(3)",
    "union with no range": "any_of: [{range: float}, {range: integer}], ifabsent: int(3)",
    "list of strings": "multivalued: true, ifabsent: string(x)",
    "list of integers": "range: integer, multivalued: true, ifabsent: int(3)",
    "list of enums": "range: Stage, multivalued: true, ifabsent: Stage(planned)",
}


def attempt(ask) -> str:
    try:
        return ask()
    except Exception as e:
        return f"{type(e).__name__}: {(str(e).splitlines() or [''])[0]}"


def describe(value) -> str:
    """A value with its type; an enum by the value it stands for."""
    text = getattr(getattr(value, "code", None), "text", None) or getattr(value, "value", None)
    return f"{text!r} (enum)" if text else f"{value!r} ({type(value).__name__})"


def pydantic_field(source: str) -> str:
    body = source[source.index("class Parcel(") :]
    field = re.search(r"^\s*held: (.*?), json_schema_extra", body, re.M)
    return field.group(1) + ")" if field else "no such field"


def measure(case: str) -> str:
    with tempfile.TemporaryDirectory() as tmp:
        schema = Path(tmp) / "schema.yaml"
        schema.write_text(SCHEMA.format(slot=CASES[case]))
        path = str(schema)
        # A generator that failed once answers wrongly when asked again, so each question gets its own.
        return "\n".join(
            [
                f"== {case}: {{{CASES[case]}}}",
                f"   gen-pydantic: {attempt(lambda: pydantic_field(PydanticGenerator(path).serialize()))}",
                f"   pydantic holds: {attempt(lambda: describe(PydanticGenerator(path).compile_module().Parcel(id='p').held))}",
                f"   dataclass holds: {attempt(lambda: describe(PythonGenerator(path).compile_module().Parcel(id='p').held))}",
            ]
        )


def main() -> None:
    logging.disable(logging.CRITICAL)
    for case in CASES:
        print(measure(case))


if __name__ == "__main__":
    main()
