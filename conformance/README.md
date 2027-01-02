# Conformance oracle

A uv-managed Python environment pinning `linkml-runtime` and the `linkml`
validator, for settling questions about LinkML metamodel semantics
against the reference implementation instead of arguing from the docs.

This is a development tool, not part of the test suite: `cargo nextest`
never touches it, and the crates' gates need no Python. Run a probe when a
semantics question comes up, record the verdict in the code or
`docs/linkml-coverage.md`, and move on.

## Snapshots

`snapshots/` holds what each probe prints at the LinkML pinned in
`uv.lock`, so a LinkML that answers a question differently shows up as a
diff instead of waiting for someone to rerun the probe:

```bash
uv run --project conformance conformance/snapshot.py          # record every probe's output
uv run --project conformance conformance/snapshot.py --check  # diff the probes against the record, exit 1 if any differ
```

Re-record in the same commit as a new or changed probe, and when the pin
moves to a LinkML that changes a verdict. A probe must print the same
thing on every run: one whose generator varies its output's order sorts
it before printing.

`.github/workflows/upstream-linkml-check.yml` runs `--check` on every PR,
and every push to `main`, that touches `conformance/`. The check is
required on `main`, so a Dependabot bump of the pin that changes a verdict
waits for review instead of auto-merging. Weekly, it also runs
it against the latest LinkML release and against LinkML's `main`, keeps one
tracking issue for each (label `upstream-linkml`) with the diff, and closes
it when the probes match again. It never moves the pin or a snapshot;
Dependabot's `conformance` group moves the pin. A differing probe is run
once more before it is reported, since several fetch from `w3id.org`, and
`--check` exits 2, not 1, when it cannot run at all.

## Usage

```bash
uv run --project conformance conformance/probe_annotations.py
uv run --project conformance conformance/probe_inlining.py
```

The inlining probe crosses every slot declaration (`inlined`,
`inlined_as_list`, neither; identifier, key-only and no-identifier
ranges) with every authored form and prints the validator's verdict on
each; it is the evidence behind `verify`'s inlining check and the
shape the JSON Schema and OpenAPI writers give each inlining.

```bash
uv run --project conformance conformance/probe_key_scoping.py
```

The key-scoping probe spells a per-class `identifier`/`key` split on one
shared `id` slot several ways and reports which ones LinkML's loader,
generators, and validator accept; it is the evidence behind the load
refusal of a slot that is both. `gen-rdf` fetches from `w3id.org`, so run
it with network access.

```bash
uv run --project conformance conformance/probe_mixin_merge.py
```

The mixin-merge probe gives a class one slot from several ancestors
(an `is_a` parent, mixins, their own parents, a redeclaring attribute)
and prints the fields `induced_slot` settles on beside the
`class_ancestors` order; it is the evidence behind the resolver's
precedence, which takes each field from the first ancestor in that order
that sets it.

```bash
uv run --project conformance conformance/probe_slot_usage_value_range.py
```

The slot-usage value-range probe narrows a shared integer slot's
`minimum_value` and `maximum_value` in two classes' `slot_usage`, tries to
widen them in two more, and prints the range `induced_slot` gives each
class and the validator's verdicts; it is the evidence that a class's
`slot_usage` can tighten the value range `verify` enforces on its records
and cannot loosen it.

```bash
uv run --project conformance conformance/probe_slot_usage_overrides.py
```

The slot-usage overrides probe restates a slot's `ifabsent`, `required`,
and `multivalued` in a class's `slot_usage`, each in both directions (a
`false` over a `true`, a `true` over silence, and a subclass's `false` over
its parent's `slot_usage` `true`, and a `true` over a slot's stated
`false`), and prints what `induced_slot` gives each class, the validator's
verdicts, and the count constraints `gen-shacl` writes on the parent's and
the subclass's shapes; it is the evidence that the nearest statement of each
wins, a stated `false` included, and that `gen-shacl`'s parent shape keeps the
`sh:minCount` the subclass's `slot_usage` drops.

```bash
uv run --project conformance conformance/probe_structural_nodes.py
```

The structural-node probe puts an enum, a union-ranged slot, and a class
rule through `gen-owl` and `gen-shacl` and prints which IRIs each output
puts in the schema's namespace, whether each structural node (list cells,
the union datatype, restrictions, property shapes, `sh:or` members) is a
blank node or an IRI, and whether the output is the same on two runs. Both
generators write every structural node as a blank node, mint no Skolem
IRI, label blank nodes by RDFC-1.0 canonicalization (`_:c14n<N>`), and
repeat byte for byte. It is the reference for how panschema's OWL and
SHACL writers name those nodes.

```bash
uv run --project conformance conformance/probe_node_shapes.py
```

The node-shape probe puts a concrete class, an abstract class, a mixin, a
subclass of both, and a class whose `class_uri` is `schema:Person` through
`gen-shacl`, and prints each class's node shape, its targets, its
`sh:closed` and `sh:ignoredProperties`, and its property shapes. Every
node shape is the class's own IRI and targets itself, `schema:Person`
included, and no shape IRI is minted. Concrete classes are closed, the
abstract class and the mixin are not, and the abstract class's ignored
properties include the slots its subclasses add. It is the reference for
how panschema's SHACL writer names a node shape.

```bash
uv run --project conformance conformance/probe_closed_shapes.py
```

The closed-shapes probe puts a concrete class, a concrete subclass of it
taking a `mixin: true` class and a concrete class as mixins, two classes
sharing a `class_uri`, and a value object through `gen-shacl`, `gen-owl`,
and `linkml-convert`, and prints each shape's `sh:closed`,
`sh:ignoredProperties`, and paths, every predicate `linkml-convert` writes
on each record, and each record a closed shape rejects with the data, OWL,
and shapes loaded together. A concrete parent is closed and ignores the
slots its subclass adds, and a record carries only `rdf:type` and its slot
values (no `rdfs:label`, no identifier triple). Two verdicts are
`gen-shacl` defects panschema does not copy: the concrete class used as a
mixin is closed against the mixing class's slots, so LinkML's own record
fails it, and the shared `class_uri` gets two `sh:closed` values. It is the
reference for how panschema's SHACL writer closes a shape and what its RDF
puts on a record.

```bash
uv run --project conformance conformance/probe_property_shapes.py
```

The property-shapes probe puts single-valued and multivalued slots, an
enum-ranged slot, `any_of` unions of classes, of scalars, of both with an
enum, of branches with a pattern or bounds, and of branches with only a
pattern, a class whose `slot_usage` puts a union over a range and a range
over a union, and a rule triggered by an enum value through `gen-shacl`,
`gen-json-schema`, and `gen-owl`, and one record through `linkml-convert`.
It asks `linkml.validator` about one value at each union slot, and runs
`gen-json-schema` again under `default_range: integer`. Every
single-valued slot gets `sh:maxCount 1`, a multivalued one only its
`maximum_cardinality`. An `any_of` becomes `sh:or` over one member per
branch: `sh:class` for a class, `sh:datatype` for a scalar, `sh:in` for an
enum. `gen-shacl` drops a branch's pattern and bounds and any `range`
beside the union; `gen-json-schema` keeps both, except a range equal to
the default range (whatever the default is), and the validator's verdicts
agree with it. `gen-owl` declares every union slot an `owl:ObjectProperty`
with no range. `gen-shacl` writes nothing for a rule. In the record, an enum value with a `meaning`
is that IRI and one without is a plain literal, and a class reference
under an `any_of` is a string literal, which fails the `sh:or` `gen-shacl`
writes for it. It is what panschema's property shapes and its record RDF
are compared against for cardinality and `any_of`.

```bash
uv run --project conformance conformance/probe_custom_types.py
```

The custom-types probe ranges a slot on each of a set of `types:` entries
(with a `pattern`, built on one with and without a pattern of its own,
with an XSD `uri`, with value bounds, with a `uri` outside XSD, root
types with a `uri` and a `base`, derived types that state a `base` of
their own) and puts them through `gen-owl`,
`gen-shacl`, `gen-json-schema`, `gen-pydantic`, `gen-sqltables`,
`linkml-convert`, and `linkml.validator`. The validator
applies the nearest pattern, the slot's own first and then each type's up
the `typeof` chain, and to a string alone. It searches the value for a
match, so `9` takes `1290`, and an anchor binds only its own branch
(`^a|b$` takes `ax` and `xb` and rejects `xa`). It takes each bound from the
nearest declaration that states it; it reads the nearest `base` up the
chain as the value's kind, a derived type's own before its parent's
(`{typeof: integer, base: str}` takes `abc` and rejects `7`), and a
type whose nearest `base` it does not know, or a root type with none, as
a string; and it never reads a type's `uri`, so `-1` is valid under
`xsd:nonNegativeInteger` and `7` is rejected under `base: str` with
`uri: xsd:integer`. It matches a `base` in any case, and reads `integer`,
`boolean`, `bool`, `double`, and `decimal` beside the names LinkML's own
types use; `base: NCName` also implies a pattern (`a b` is rejected),
which panschema does not apply. `gen-json-schema`, `gen-pydantic`, and
`gen-sqltables` follow the `base` too (`int` is an `integer`, an `int`,
and an `INTEGER`). LinkML's runtime is stricter than its validator:
`linkml-convert` refuses a root type with no `base`, a root type whose
`base` is not one of the runtime's own classes (`bool`, `integer`,
`double`), and any record with a value at a derived type that restates
its `base`, since the runtime reads such a value by the type's `typeof`.
A union branch that names a type takes the
type's pattern whether or not the type is the default range, and takes
the type's bounds. A branch naming the default range beside its own
union does not bind that range's kind (`12345` as a number is valid
under the string type `Zip` there), as a slot's default range beside a
union does not. A branch naming another type beside its own union binds
both: under a string type with a union of `decimal` and `date`, only a
date's text is valid, and `linkml-convert` writes it as a plain string. `gen-shacl`
writes the nearest `uri` as `sh:datatype`, drops a type's bounds, and
writes a slot's pattern beside its type's and an integer type's pattern,
both of which the validator does not apply. `linkml-convert` writes each
value as a literal of the nearest `uri`, including one outside XSD
(`"0.5"^^ex:Quotient`) and one the datatype cannot hold
(`"tomorrow"^^xsd:dateTime`), and types a union value by its branches'
ranges alone, so `11` beyond a bounded type's branch is still an
`xsd:integer`. `gen-owl` declares a type an `rdfs:Datatype`
only with types as literals, at its own `uri` or else its CamelCased name,
and gives a typed slot no `rdfs:range`. It restates an XSD datatype a
type's `uri` names (`xsd:dateTime owl:equivalentClass xsd:string`, which
OWL 2 forbids for a built-in datatype), intersects a derived type with
the type it is built on (so `LocalZip` keeps `Zip`'s pattern, where the
validator replaces it), writes each pattern as the `xsd:pattern` facet
verbatim (where XSD anchors a pattern at both ends and reads `^` and `$`
as plain characters, so `^9` admits only the string `^9`), and makes a class's IRI that a type's `uri` names
both an `owl:Class` and an `rdfs:Datatype`, which OWL 2 DL forbids;
`linkml-lint` reports none of it. It is what `verify`, the property shapes, and the record RDF are compared
against for a custom type. `gen-owl` and `gen-shacl` fetch from
`w3id.org`, so run it with network access.

```bash
uv run --project conformance conformance/probe_foreign_slot_uris.py
```

The foreign-slot-URI probe gives a main schema and a library it imports
each a native slot, a slot mapped to a `dcterms:` term, and a slot renamed
inside its own namespace, plus an attribute mapped to `schema:name`. Each
slot's native IRI (`get_uri(native=True)`) is in the namespace of the
schema that defines it, `lib:creator` for the library's slot mapped to
`dcterms:creator`, so LinkML keeps the defining schema through an import.
`linkml-convert` and `gen-shacl` use the `slot_uri`. `gen-owl` declares
each slot at its native IRI by default, so it never mentions
`dcterms:title` and describes `main:title`, which no record uses; with
`--no-use-native-uris` it declares the `slot_uri`, foreign terms
included, with a label and, for a range other than a string, a range
(`dcterms:extent` ranges on `linkml:Integer`, `dcterms:title` on
nothing). It writes no `rdfs:domain` either way. It is the evidence behind the OWL writer declaring a slot whose
`slot_uri` is outside its defining schema's namespace by type alone.
`gen-owl` fetches from `w3id.org`, so run it with network access.

```bash
uv run --project conformance conformance/probe_mixin_flag.py
```

The mixin-flag probe runs `gen-sqlddl`, `gen-shacl`, `gen-json-schema`,
`gen-pydantic`, and `gen-owl` over an abstract class, a `mixin: true`
class, and a concrete class using both, prints what each generator emits
for them, and asks `linkml-validate` whether it accepts a record typed as
each. Every generator gives the abstract class and the mixin a table, a
shape, a definition, and a model, and the validator accepts both records:
LinkML enforces neither flag, and both say the class holds no records of
its own. It is the evidence behind the Postgres writer emitting no table
for either while the SHACL and JSON Schema writers keep the shape and the
definition. `gen-owl` fetches from `w3id.org`, so run it with network
access.

```bash
uv run --project conformance conformance/probe_permissible_value_iri.py
```

The element-IRI probe puts a class, slots, and enums named outside
LinkML's usual casing, with enum values that contain a space, a slash, or
a non-ASCII letter, through `gen-owl` under a `/` and a `#` default
prefix, and prints the IRI each element gets; it is the evidence behind
the casing of a default element IRI and the percent-encoded
`{enum IRI}#{value}` form of a permissible value's IRI.

```bash
uv run --project conformance conformance/probe_merge_imports.py
```

The merge-imports probe gives a main schema an import, and the import two
imports of its own, colliding on purpose, and compares the unmerged schema
(what `gen-owl` projects) with `SchemaView.merge_imports` and with
`gen-linkml --mergeimports` reloaded standalone: which definition and prefix
binding win, what provenance survives, whether `linkml:types` stays an
import, and the IRI and range an imported element ends up with. It is the
evidence behind the loader minting an imported element under its own file's
default prefix and typing a rangeless imported slot from the root's
`default_range`; the merged files `gen-linkml` writes move every imported
element into the root's namespace, which is why they are not the reference
for meaning.

```bash
uv run --project conformance conformance/probe_identifier_columns.py
```

The identifier-columns probe runs `gen-sqlddl`, `gen-json-schema`, and
`gen-pydantic` over a schema in which every class has an identifier and a
root holds some parts through an `inlined_as_list` slot. `gen-sqlddl`
gives each such part a column naming its holder (`Part."Holder_id"`, a
foreign key) and keeps a linking table for a multivalued slot that is not
inlined. Every id is a `TEXT` column, whether its range is `string` with a
pattern, `uri`, `uriorcurie`, or a type derived from `uriorcurie`, and no
generator acts on `implicit_prefix`. `gen-json-schema` puts `format: uri`
on a `uri`-ranged id, and on a reference to a class it identifies, and
carries an id's `pattern` (not onto a reference); `gen-sqlddl`
emits no `CHECK` for one. It is the evidence behind the Postgres writer
keeping an IRI id a `text` column rather than `uuid`. The pattern `CHECK`
on that column is panschema's own choice, as on any patterned column.

```bash
uv run --project conformance conformance/probe_anonymous_records.py
```

The anonymous-records probe holds records of a class with no `identifier`
or `key` in a list, as a single value, nested in another such record, and
twice under one `name`, and prints `linkml-validate`'s verdict and the
Turtle `linkml-convert` writes. Each record is a blank node typed by its
class, with no `rdfs:label`; two sharing a `name` are valid and stay two
nodes. A bare string or a dict spelling where such a record belongs is
rejected, and the validator's paths count entries from 0
(`/parcels/0/stamps/0`). It is the evidence behind a record with no
identifier having no IRI in the instance model, projecting as a blank node,
and being named in a finding by its place in the data, and behind `verify`
reporting a key on a dict of such records.

```bash
uv run --project conformance conformance/probe_null_values.py
```

The null-values probe sets one slot of a record to `null` (a scalar, an
inlined record, a reference, a list of each, a required scalar, and a
type designator), or puts a `null` inside a list of scalars, of records,
or of references, or gives an entry of an identifier-keyed dict a `null`
body, and prints `linkml-validate`'s verdict and the Turtle
`linkml-convert` writes. A slot set to `null` is valid and writes no
triple, whatever its range; a required slot set to `null` is refused
(`None is not of type 'integer'`), and so is a `null` inside any list,
the container's own included. A type designator set to `null` is refused
too, at a single class range and at an `any_of` union, where leaving the
designator out is valid. A dict entry with a `null` body is a record
carrying only its key (`ex:b9 a ex:Bin`), refused when its class
requires another slot (`code must be supplied`). The two tools split on
a slot a rule requires set to `null`: `linkml-validate` checks the YAML
as written, where the key is present, and accepts it, while
`linkml-convert` loads the record through the runtime, which drops the
`null`, and refuses it as missing. (`linkml-convert` refuses even a
designator naming a valid subclass or union member, so for the
designator cases only the validator's verdict counts.) It is the
evidence behind `verify` reading a slot set to `null` as absent, a
rule's required slot included, as the runtime does, reporting a `null`
inside a list as a value outside the slot's range and a type designator
set to `null` as one that names no class, and reading a dict entry's
`null` body as a record with only its key.

```bash
uv run --project conformance conformance/probe_dict_keys.py
```

The dict-keys probe keys an entry of an identifier-keyed dict with a
YAML string, an integer, a boolean, a float, and a string spelling a
number, and gives two more entries a body naming the record too,
agreeing with the key or not. It prints `linkml-validate`'s verdict and
what `linkml-convert` loads.

The validator accepts every key, since JSON writes a key as a string.
The runtime, loading a text identifier to JSON, spells an integer key as
its digits (`"42"`) and a boolean or a float as Python does (`"True"`,
`"1.5"`). For an integer identifier it parses the key by that range,
refusing `ex:b1` (`invalid literal for int()`). It refuses a body whose
id disagrees with its key (`does not match key`). It also fails on every
key of an integer identifier, `42` included (`id value (42) does not
match key (42)`), which reads as a runtime defect rather than a verdict.

It is the evidence behind `verify` reading an integer key as the string
it spells and its identifier's value as that identifier's range reads
it, asking for a boolean or a float key to be quoted, and reporting a
body that disagrees with its key.

```bash
uv run --project conformance conformance/probe_inlined_self.py
```

The inlined-self probe has a record name a copy of itself inline: a stub
carrying only its id, a copy restating its fields, a copy contradicting
them, and one contradicting them while holding another record, with
another record inline for contrast. It prints `linkml-validate`'s
verdict and the Turtle `linkml-convert` writes. A stub or a restatement
is the one record, keeping the holder's own fields and citing itself
(`ex:p1 ex:sender ex:p1`). A contradicting copy validates too, and the
RDF merges both values; a record that copy holds is kept as a record of
its own (`ex:p2 a ex:Parcel`). A stub leaving out a slot its class
requires is refused where it sits (`'label' is a required property in
/parcels/0/sender`), and a dataset container that is a record may hold a
stub of itself, as any record may. It is the evidence behind `verify`
reading such a copy as the holder, cited, keeping the holder's fields,
and checking the copy where it sits. Reporting a contradicting copy as a
duplicate identifier is panschema's own rule, as it is for any record
defined twice.

```bash
uv run --project conformance conformance/probe_json_schema_null.py
```

The JSON Schema null probe runs LinkML's `gen-json-schema` over one class
whose slots cover the shapes panschema writes (text, a number, an enum, a
reference, an inlined record, a union of classes, a list, a list of
records, two dicts of records, a type designator, and a required slot of
each kind) and prints each property's schema, with the definition a dict
entry's body takes.

An optional property may be `null`: `null` joins its `type`
(`["string", "null"]`), or sits beside a referenced definition or a union
as one more `anyOf` branch. A required property never may. Two cases look
nullable and are not. A type designator's `type` allows `null`, but its
`enum` of class names does not, so a `null` there is refused. A dict
entry's body may be `null` only when its class requires nothing beyond
its key: `bins`, whose class has only an id, takes a `null` body, and
`lockers`, whose class also requires a `code`, does not.

It is the evidence behind panschema's JSON Schema letting an optional
slot be `null`, which LinkML reads as absent, and refusing a `null`
designator and a `null` body where the entry's class requires more.

```bash
uv run --project conformance conformance/probe_definition_names.py
```

The definition-names probe runs `gen-json-schema` over classes named with a
space, underscores, lower case, and punctuation, and over a pair whose names
differ only in spelling, and prints the names of the definitions each schema
gets and the references to them.

LinkML names a definition by its `camelcase`: `named thing` is `NamedThing`
and `my_item` is `MyItem`. A comma is dropped, and other punctuation is kept
(`Rod/Bar`). It writes that `/` into the reference as it is, where a JSON
Pointer reads it as a step down, so the reference resolves to nothing;
panschema escapes it. Of two classes that take one name, `gen-json-schema` writes one
definition and says nothing of the other.

It is the evidence behind the names panschema gives the definitions of its
JSON Schema and the components of its OpenAPI output. Refusing two classes
that take one name, and in the OpenAPI output a class whose name no component
can have, are panschema's own rules.

```bash
uv run --project conformance conformance/probe_enum_definitions.py
```

The enum-definitions probe runs `gen-json-schema` over a class with a slot of
each shape that can range on an enum, then over enums with names of several
spellings, one that no slot uses, one with no permissible values, and ones
that share a name with another enum or a class. It prints the definition each
enum gets and the property each slot gets.

LinkML defines every enum once, used or not, under the name it would give a
class, and every slot refers to it with a `$ref`. The definition has
`type: string` beside the `enum`, and an enum with no permissible values has
the type alone, so it takes any string. Where two enums take one name, the
last is kept, and where an enum and a class do, the class is, with no message
either way.

It is the evidence behind the enum definitions in panschema's JSON Schema and
OpenAPI outputs. Refusing two that take one name is panschema's own rule.

```bash
uv run --project conformance conformance/probe_open_enum.py
```

The open-enum probe ranges a slot on an enum with no permissible values. It
runs `linkml-validate` over a string and a number there, and prints what
`gen-owl` and `gen-pydantic` make of the slot and the enum.

The validator accepts the string and refuses the number. `gen-owl` keeps the
slot an object property limited to the enum's class, and `gen-pydantic` makes
the enum a subclass of `str`.

It is the evidence behind what panschema does with such an enum: `verify`
takes any string, generated Rust makes the enum an alias of `String`, and a
record's value is an IRI in RDF. That IRI, built as a listed value's is, is
panschema's own.

```bash
uv run --project conformance conformance/probe_required_collections.py
```

The required-collections probe gives a record four required collections
(a list of strings, a list of references, a list of inlined records, and
a dict of records) and one optional list. Three more lists ask what makes
a list required: `pairs` has a `minimum_cardinality` and no `required`,
`waived` is `required` with `minimum_cardinality: 0`, and `preset` is
`required` with an `ifabsent`. The probe leaves each slot out, sets it to
`null`, sets it empty, or fills them all, and prints `linkml-validate`'s
verdict and what `linkml-convert` loads for the slot. Then it prints the
field each slot becomes in `gen-pydantic` and `gen-rust`.

The validator refuses a required collection left out (`'tags' is a
required property`) or set to `null` (`None is not of type 'array'`),
and accepts it empty; the runtime refuses all three (`tags must be
supplied`). The optional list passes every case in both. `gen-pydantic`
types a required collection with no default (`Field(default=...)`) and
an optional one as `Optional[...] = None`. `gen-rust` gives every
collection `serde(default)`, required or not, so its types read a
required collection left out as empty, which the validator refuses.

`required` alone decides whether a list must be there. `pairs` may be
left out or set to `null`, and its `minimum_cardinality` binds only a
list the record carries (`[] is too short`); `waived` is refused left
out, whatever its `minimum_cardinality: 0`. The validator refuses
`preset` left out, and the runtime fills it from its `ifabsent`
(`["x"]`).

It is the evidence behind panschema's generated Rust giving a `required`
list or dict no serde default and taking it in `new()`, where one that
is not `required` reads absence and `null` as empty whatever its
`minimum_cardinality`, and behind a required list that declares
`ifabsent` taking its default when it is left out and refusing a `null`.

```bash
uv run --project conformance conformance/probe_ifabsent_ranges.py
```

The ifabsent-ranges probe gives one slot a range and an `ifabsent` whose
form may name another type (`int(3)` at a float, a bare `true` at a
string, `Phase(planned)` at the enum `Stage`), and prints the field
`gen-pydantic` writes and the value the generated dataclasses and
pydantic model hold for a record that leaves the slot out. Each case is a
schema of its own, since the generators refuse a whole schema over one
default they cannot read.

The range decides the type and how the text reads; the form's name is
ignored. A float takes `int(3)` as `3.0`, an integer takes `string(7)` as
`7` but refuses a fraction or an exponent, even a whole one (`float(3.0)`,
`float(1e3)`), a string takes the text, one pair of quotes aside, and an
enum takes a permissible value under any form name. A boolean takes only
`true` or `false`, in either case of the first letter. A date, time, or
datetime takes text that spells one Python can hold (no February 30th,
year 0, or hour 24), a plain date with no zone, and `date_or_datetime`
takes a date or a datetime. Text the range cannot hold gives no usable
default: the generator raises an error, or writes Python that does not
run. The dataclasses hold a list's default as its one element, where the
pydantic model fails to build. It is the evidence behind
`panschema_model::defaults`, which reads a default for the generated Rust
and the HTML docs alike.

panschema reads some defaults differently. Each of these gives none: the
generated Rust says so in a `// WARNING:` comment, and the HTML docs show
the `ifabsent` as the schema declares it.

- a bare `class_curie` or another computed form, which the metamodel
  defines as a computed value and the generators write as text
  (`class_curie`), as a type name (`default_range`), or not at all
  (`bnode`);
- a union, which LinkML reads as its slot's own range or a string;
- a date or time in generated Rust, which the Rust writer does not yet
  spell (the HTML docs show it);
- an integer that does not fit in 64 bits;
- a form with a parenthesis inside it, or a quoted value with that quote
  inside it (`f(x) and g(y)`, `string(a(b))`, `"a" or "b"`), which LinkML
  ends at that character (`x`, `a`, `a`).

And these give a different value with no warning:

- LinkML also ends text that is no form at its first parenthesis, and a
  form's value at any quote, so `see (a)` is `see ` and `string(a"b)` is
  `a`, where panschema keeps the whole text;
- `string(bnode)` states the text `bnode`, where LinkML reads the
  computed form inside any other;
- a CURIE stays as written (`ex:a`), where the dataclasses expand it.

```bash
uv run --project conformance conformance/probe_value_arity.py
```

The value-arity probe checks what LinkML does when a slot gets the
wrong number of values. A single-valued slot should hold one value and a
multivalued slot should hold a list, and the probe breaks that three
ways: a list where one value belongs (`label: [L]`), one value where a
list belongs (`tags: north`), and a list inside a list
(`tags: [[a, b]]`). It tries each on a slot holding text and on a slot
holding a reference to another record, and prints what
`linkml-validate` says and what `linkml-convert` loads.

The validator rejects all three, and a one-entry list is rejected the
same as a longer one (`['L'] is not of type 'string'`, `'north' is not
of type 'array'`). `linkml-convert` is more forgiving: it turns
`tags: north` into a one-entry list, and turns `label: [L]` into the
text `"['L']"`. `verify` follows the validator. It reports each case and
loads none of these values, which also matches the Rust panschema
generates, since those types cannot hold them.

A second set of cases gives a list a minimum of two records and asks
what counts toward it. An entry the validator cannot read still counts:
`[7]` is reported as too short and as a bad entry, while a good record
beside a bad entry (`[{id: a1}, 7]`) is long enough and only the entry is
reported. One value where the list belongs (`7`) is reported only as not
a list. `verify` counts the same way.

```bash
uv run --project conformance conformance/probe_vessel_fields.py
```

The vessel-fields probe breaks one field at a time of a `tree_root`
container that declares no identifier (a `null` in its list of scalars,
an object or a wrong-kind value at a scalar slot, a field its class does
not declare, a bare number or a record at its union of classes, a
required slot left out, a number where its required collection belongs,
a bare string where a list belongs, a list where one value belongs, a
list inside its collection, and a boolean or a number at its reference
to a class with a string identifier) and prints `linkml-validate`'s
verdict. Each is refused, as on any record, the number in place of the
collection with one error (`7 is not of type 'array'`). An id at the
union is accepted, and so is a number at a range that also allows
integers, whether it joins them with one class or two. At a reference to
a class whose identifier is an integer, a number is accepted, alone or
in a list, and a quoted one is refused (`'42' is not of type
'integer'`). The tools split on an empty list at the required collection:
`linkml-validate` accepts it and `linkml-convert`, loading through the
runtime, refuses it (`shelves must be supplied`). The same container
declaring an identifier and leaving it out is refused too (`'id' is a
required property`). It is the evidence behind `verify` checking a
container's own fields whether or not the container is a record, and
reading a value at its class-ranged slots as a record's, reading
an empty list at a required slot as absent, as the runtime does, and
reporting a record written inline at a union that declares references.

```bash
uv run --project conformance conformance/probe_scalar_citations.py
```

The scalar-citations probe sets one value at a time at slots shared by a
`tree_root` container and its records, once on each, and prints
`linkml-validate`'s verdict. `Bin` and `Box` name their records by an
integer identifier, `Shelf` by a string, and `Can` has only an integer
`key`. At a slot that declares references, a bare integer cites an
integer-identified record, and so do `42.0` and an integer past the
largest signed 64-bit one; a quoted `'42'` is refused (`'42' is not of
type 'integer'`), and so is `42.5`. At a union of a string- and an integer-identified class
an integer is accepted, alone or in a list beside an id, and at a union
of two integer-identified classes a quoted one is refused. At a slot that
holds its records inline (a list, a dict, a single record, or a class
with only a key, integer or string) every scalar is refused, an id
string included (`'s1' is not of type 'object'`). A union of the two
classes reads its branches as references whatever the slot declares: at
`inlined_as_list` or `inlined` it accepts an id or an integer citing a
record, and at `inlined_as_list` it refuses a record of an identified
class written inline. A union with a class that has no identifier
accepts an id too, inlined or not, and a record of that class inline. The container and a record read alike. It is
the evidence behind panschema's one rule for a scalar at a class-ranged
slot, and behind `verify` checking the value that cites a record at a
union. panschema refuses an id string where a slot declares inlining,
at one class or a union. LinkML's `main` branch reads an inlined union
that way too, so the union verdicts recorded here flip when the pin
moves past it; `docs/linkml-coverage.md` records that, and the string
panschema still reads as a citation at a key-only class's slot that
declares nothing.

```bash
uv run --project conformance conformance/probe_metamodel_extension.py
```

The metamodel-extension probe spells one count-bound declaration on a
slot every way LinkML offers for a tool's own meaning: an annotation
(bare, under a declared prefix, under an undeclared one), an extension,
`instantiates:` a metaclass with the fields as annotation tags or as one
structured value (the metaclass imported, not imported, or undefined),
and a bare metaslot key. It gives each a typo'd or missing field,
declares each on the slot and in a class's `slot_usage`, and reports
each tool's output as its difference from a control schema with no
declaration. A bare metaslot key is refused by the loader,
`linkml-lint`, `linkml-validate`, and every generator. Every other
spelling loads, and `induced_slot` hands it to a subclass from
`slot_usage`. Nothing checks a value: the loader, `linkml-lint`, and
`linkml-validate` against the metamodel accept a typo'd field, a
missing required field, and a metaclass that is not imported or does
not exist, and the `InstantiatesValidationPlugin` finds nothing (it is
off by default, and its source reads `instantiates` on classes only).
`gen-json-schema` emits nothing for any spelling, and `gen-owl` and
`gen-shacl --include-annotations` emit nothing for an extension. An
annotation reaches `gen-owl` as a property in the consumer schema's
namespace when its tag is bare, under its own prefix when that prefix
is declared, and not at all when it is not. `gen-shacl` puts a bare tag
in predicate position as a literal, which RDF does not allow, and an
undeclared prefix as an IRI whose scheme is the prefix. Both write a
structured value as the Python repr of the object. A value does fail
`linkml-validate` when it is validated as data against the metaclass.
It is the evidence behind the spelling of schema-declared slot
semantics. `gen-owl` and `gen-shacl` fetch from `w3id.org`, so run it
with network access.

Run it against LinkML's `main` (at 2026-11-25, `eff06809d4`) to see
what the next release changes:

```bash
uv run --no-project --python 3.13 \
  --with "linkml-runtime @ git+https://github.com/linkml/linkml@main#subdirectory=packages/linkml_runtime" \
  --with "linkml @ git+https://github.com/linkml/linkml@main#subdirectory=packages/linkml" \
  python conformance/probe_metamodel_extension.py
```

At `eff06809d4` every verdict matches 1.12.1 but one: in the flat
`instantiates:` form with the metaclass imported, `gen-owl` and
`gen-shacl` write each field under the IRI of the metaclass slot that
declares it (`pm:counted_slot`), from linkml/linkml#4157. Nothing checks
a value there either.

Load an arbitrary schema through the reference implementation:

```bash
uv run --project conformance python -c \
  "from linkml_runtime.utils.schemaview import SchemaView; SchemaView('path/to/schema.yaml')"
```

Add a probe script per topic as questions come up; keep each one small
and self-explaining, with the panschema behavior it checks named in the
docstring.
