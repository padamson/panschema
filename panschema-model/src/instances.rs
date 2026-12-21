//! First-class A-box instance model.
//!
//! An [`InstanceSet`] is a flat, id-keyed collection of typed instance
//! records — the hub every instance consumer (the instance graph today; RDF
//! and data validation next) goes through, independent of where the
//! instances came from. Today they come from OWL `NamedIndividual`s
//! (`from_owl_annotations`); the LinkML instance-data reader populates the
//! same model.

use crate::linkml::SchemaDefinition;

/// A typed reference from one instance to another — a slot assertion
/// whose value is another instance's identifier (a graph edge).
#[derive(Debug, Clone, PartialEq)]
pub struct Reference {
    pub property: String,
    /// The target instance's `id` (not its IRI).
    pub target: String,
    /// The target lies outside this dataset — an absolute IRI, or a CURIE
    /// against a prefix the schema declares. Such a reference names no
    /// record here by design, so it is exempt from the dangling check and
    /// reported as a cross-graph edge instead of an error.
    pub external: bool,
}

/// A format-neutral scalar value read from instance data, retaining its kind so
/// a validator can check numeric bounds without re-parsing and distinguish a
/// literal from a reference.
#[derive(Debug, Clone, PartialEq)]
pub enum ScalarValue {
    String(String),
    Integer(i64),
    Float(f64),
    Boolean(bool),
}

/// One authored value of a slot: a scalar literal, a reference to another
/// instance by its `id`, or a value whose YAML kind didn't fit the slot's range
/// kind (an object where a scalar is declared, or a non-identifier scalar where
/// a class reference is declared). The mismatch is recorded rather than dropped
/// so a validator can flag it; the payload is the value's [`ValueShape`].
#[derive(Debug, Clone, PartialEq)]
pub enum InstanceValue {
    Scalar(ScalarValue),
    /// A reference to another instance by id. `held` marks the edge as
    /// containment rather than citation: the target was materialized at
    /// this edge (an inlined mapping), or the slot is one of the dataset
    /// container's multivalued collection slots — single-class or union —
    /// which hold their records by role (a single-valued container slot
    /// follows the record-level rules). A held edge is still a reference
    /// for range and integrity checks; consumers asking "who cites this
    /// record" skip held edges. Restating an already-materialized record
    /// as an inline mapping is a citation, not containment. `written` is
    /// how the data gave it: a string or a number cites the record, which
    /// LinkML's validator reads as that value; an object is the record.
    Reference {
        target: String,
        held: bool,
        written: ValueShape,
    },
    Unexpected(ValueShape),
}

/// How a value was written: one a slot could not take, or a reference
/// ([`InstanceValue::Reference`]); or what stands in a slot whose
/// authored value loaded nothing. Its display is the phrase a
/// message names it by ("an object").
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueShape {
    Null,
    Boolean,
    Number,
    String,
    Object,
    List,
    /// A value of no other shape, such as a tagged one.
    Other,
    /// One value where a multivalued slot holds a list. It stands for the
    /// slot's whole value and is its only value, so it is nothing to
    /// count.
    NotAList,
    /// A value that loaded nothing and is reported on its own as an
    /// unusable entry: one entry of a list or a dict, or a slot's one
    /// value. It still counts as a value the slot was given, as LinkML
    /// counts it (`conformance/probe_value_arity.py`).
    UnusableEntry,
}

impl std::fmt::Display for ValueShape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Null => "a null",
            Self::Boolean => "a boolean",
            // Deliberately coarser than the scalar-kind vocabulary: this
            // phrases a YAML value that fit no slot at all, where the
            // integer/float split carries no information.
            Self::Number => "a number",
            Self::String => "a string",
            Self::Object => "an object",
            Self::List => "a list",
            Self::Other => "a tagged value",
            Self::NotAList => "one value where a list belongs",
            Self::UnusableEntry => "an unusable entry",
        })
    }
}

/// One record whose authoring fell short of a slot's `expand_against`
/// declaration; each kind carries its own story, and validation words
/// each in its own sentence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExpansionGapKind {
    /// The record supplied no usable base: what it held instead. Its
    /// bare values were read as authored.
    UnusableBase(&'static str),
    /// The record authored one or more inline records at a slot whose
    /// declaration expects external references — one finding per
    /// claiming record and slot, whatever the authoring spelling.
    InlineRecord,
}

/// One record whose authoring fell short of a slot's `expand_against`
/// declaration — reported rather than silent.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExpansionGap {
    pub record: String,
    pub slot: String,
    pub base_slot: String,
    pub kind: ExpansionGapKind,
    /// The containing record whose base was unusable, when the defect
    /// is not the record's own.
    pub supplied_by: Option<String>,
}

/// The base an `expand_against` slot's bare values concatenate onto,
/// resolved once per record and field: either the base slot's single
/// string value — the record's own, or the nearest containing record's
/// — or why none could be used. A gap is recorded only when a bare
/// value actually meets a defect — a record whose values are all fully
/// spelled owes no base.
#[derive(Clone, Copy)]
struct ExpandBase<'a> {
    base_slot: &'a str,
    /// The containing record that supplied the base (or its defect),
    /// when the record's own mapping did not — a finding names it, so
    /// the author is sent to the right line.
    supplied_by: Option<&'a str>,
    /// The base value, or why none could be used.
    resolved: Result<&'a str, NoBase>,
}

/// Why an `expand_against` slot's bare values have no base.
#[derive(Clone, Copy)]
enum NoBase {
    /// A value was there and cannot be used, for this reason.
    Unusable(&'static str),
    /// Neither the record nor any record holding it states the base.
    Absent,
}

impl NoBase {
    fn reason(self) -> &'static str {
        match self {
            Self::Unusable(reason) => reason,
            Self::Absent => "no value (nor does any containing record)",
        }
    }
}

/// Classify one authored value as an expansion base: a non-empty
/// string is the base, null is absence (the containment walk continues
/// past it), and anything else present is unusable with its reason —
/// the one classification the record's own lookup and the ancestor
/// frames share, so the same value can never read differently by path.
fn classify_base(value: &serde_norway::Value) -> Result<Option<&str>, &'static str> {
    match value {
        serde_norway::Value::String(base) if !base.is_empty() => Ok(Some(base)),
        serde_norway::Value::String(_) => Err("an empty value"),
        serde_norway::Value::Null => Ok(None),
        serde_norway::Value::Sequence(_) => Err("a list where a single value is needed"),
        _ => Err("a non-string value"),
    }
}

/// A record's own answer for its expansion base — typed, so the
/// walk-or-not decision is a variant, not a sentinel-string comparison.
enum OwnBase<'a> {
    Absent,
    Unusable(&'static str),
    Value(&'a str),
}

/// The record's base value for expansion: the base slot's value in its
/// raw mapping, or — when the base slot is the identifier a dict-keyed
/// collection supplies as the key — that key.
fn base_from_mapping<'a>(
    map: &'a serde_norway::Mapping,
    base_slot: &str,
    dict_key: Option<&'a str>,
    id_slot: Option<&str>,
) -> OwnBase<'a> {
    match map.get(base_slot).map(classify_base) {
        Some(Ok(Some(base))) => OwnBase::Value(base),
        Some(Err(reason)) => OwnBase::Unusable(reason),
        Some(Ok(None)) | None => match dict_key {
            Some(key) if id_slot == Some(base_slot) => OwnBase::Value(key),
            _ => OwnBase::Absent,
        },
    }
}

/// One containing record's expansion frame: its id — so a finding can
/// name the record that supplied a defective base — and its candidates
/// for the declared base slots its class actually carries as scalars.
/// A stray same-named field, a slot of some other class, or a
/// class-ranged slot (whose values are references, not a namespace
/// string) never enters a frame, mirroring the declared-slot guard the
/// record's own resolution enforces.
struct ExpandFrame {
    record: String,
    bases: std::collections::BTreeMap<String, Result<String, &'static str>>,
    /// The record's class when it is named by its authored identifier, so
    /// an inline copy of it can be recognized as it; a key is unique only
    /// within its container.
    copyable: Option<String>,
}

/// A slot's authored value(s) on an instance, keyed by slot **name** (not the
/// display label) so a consumer can resolve the slot's constraints. Multivalued
/// slots carry several values.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotValue {
    pub slot: String,
    pub values: Vec<InstanceValue>,
}

/// One A-box instance: a typed record, found in its dataset by `id`.
#[derive(Debug, Clone, PartialEq)]
pub struct Instance {
    pub id: String,
    /// Full IRI for display (curie-expanded); `None` when unknown.
    pub iri: Option<String>,
    /// `true` when `iri` is a curie whose prefix wasn't declared.
    pub uri_unresolved: bool,
    pub label: String,
    pub description: Option<String>,
    /// Class ids this is an instance of (resolvable to class cards).
    pub types: Vec<String>,
    /// Literal-valued property assertions: `(property label, value)`.
    pub literals: Vec<(String, String)>,
    /// Object-valued assertions to other instances.
    pub references: Vec<Reference>,
    /// The complete authored assignments, keyed by slot name and typed — the
    /// validation view (see ADR-008). Distinct from the display-oriented
    /// `literals`/`references`: this includes the identifier and label slots and
    /// keeps each value's kind. Empty for readers that don't populate it yet
    /// (e.g. the OWL-individual reader).
    pub slot_values: Vec<SlotValue>,
    /// The IRI of the `tree_root` individual this record belongs to, when the
    /// dataset has one. A bare id mints beneath it, so the same id in two
    /// datasets denotes two individuals. Applied when the data is read and
    /// never written back to it, so already-authored files need no rework.
    /// `None` for a vessel-rooted dataset, which mints as it always has.
    pub scope: Option<String>,
    /// `true` for a record the data gives no identity: its class declares
    /// no `identifier` or `key`, or the record omits the value. `id` is
    /// then its place in the data (`p1.stamps[0]`), unique within the
    /// dataset and stable only while the data keeps its order. Such a
    /// record has no IRI and is never the same individual as another.
    pub anonymous: bool,
}

impl Instance {
    /// Every authored value at `slot`, across however many entries carry it.
    pub fn values_at<'a>(&'a self, slot: &'a str) -> impl Iterator<Item = &'a InstanceValue> {
        self.slot_values
            .iter()
            .filter(move |sv| sv.slot == slot)
            .flat_map(|sv| &sv.values)
    }
}

/// Why a union-ranged entry chose no member, phrased to follow
/// "entry `k` …" — one spelling for every reporting site.
const UNION_AMBIGUITY_REASON: &str = "names no single class of the union range — give it a \
                                      field only the intended member declares, or a type \
                                      designator naming one";

/// What a mapping's authored keys say about which class it instantiates.
enum ClassChoice {
    /// The one class the record builds as.
    One(String),
    /// Several classes fit equally, or an explicit designator answered
    /// nothing — reported, never guessed.
    Ambiguous,
    /// The mapping reads as an identifier-keyed dict of records, not a
    /// record at all ([`WRAPPED_DICT_REASON`]).
    WrappedDict,
}

/// Why a null among a class slot's records is refused, phrased to follow
/// "entry …".
const NULL_ENTRY_REASON: &str = "is a null; a null names no record";

/// Why a list inside a collection's list is refused.
const NESTED_LIST_REASON: &str = "is a list inside the collection's list; write its entries in \
                                  one list";

/// Why a value that reads as an id-keyed dict of records is refused
/// where one record belongs, phrased to follow "entry …" — one spelling
/// for every depth and cardinality. [`field_named_key_reason`] is the
/// mirror-image refusal; the pair is one vocabulary.
const WRAPPED_DICT_REASON: &str = "reads as an identifier-keyed dict of records, not one \
                                   record — no key names a field of the range; give each \
                                   record its own entry in a multivalued collection";

/// Why a dict entry keyed like a member's own field is refused — the
/// other direction of the list-vs-dict confusion [`WRAPPED_DICT_REASON`]
/// reports.
fn field_named_key_reason(key: &str) -> String {
    format!(
        "is named like a field of the range (`{key}`), not a record id — wrap records in a list"
    )
}

/// Whether a reference to `target` points outside the dataset being
/// read. A record named by its place is the dataset's own, whatever
/// prefix the record holding it gave that place.
fn leaves_dataset(
    schema: &SchemaDefinition,
    anonymous_ids: &std::collections::HashSet<String>,
    target: &str,
) -> bool {
    points_outside_dataset(schema, target) && !anonymous_ids.contains(target)
}

/// What one class-ranged container slot carried.
struct ContainedSlot {
    slot: String,
    /// Each value read from it, in order: a record or a value of the
    /// wrong kind.
    ids: Vec<Contained>,
    /// How many of its entries were reported unusable.
    unusable: usize,
}

/// One value a container's class-ranged slot gave: a record, whether the
/// container holds it, and how the data wrote it, or a scalar no record
/// answers to.
enum Contained {
    Record {
        id: String,
        held: bool,
        written: ValueShape,
    },
    Unexpected(ValueShape),
}

impl Contained {
    /// A record written as an object, inline or restating one.
    fn object((id, held): (String, bool)) -> Self {
        Self::Record {
            id,
            held,
            written: ValueShape::Object,
        }
    }
}

/// Give the container `inst` an edge to each record its class-ranged
/// slots held, by slot, and an unusable-entry shape for each entry
/// reported unusable.
fn attach_contained(
    schema: &SchemaDefinition,
    anonymous_ids: &std::collections::HashSet<String>,
    inst: &mut Instance,
    contained: Vec<ContainedSlot>,
) {
    for ContainedSlot {
        slot,
        ids,
        unusable,
    } in contained
    {
        for _ in 0..unusable {
            push_slot_value(
                &mut inst.slot_values,
                &slot,
                InstanceValue::Unexpected(ValueShape::UnusableEntry),
            );
        }
        for contained in ids {
            let (id, held, written) = match contained {
                Contained::Record { id, held, written } => (id, held, written),
                Contained::Unexpected(shape) => {
                    push_slot_value(
                        &mut inst.slot_values,
                        &slot,
                        InstanceValue::Unexpected(shape),
                    );
                    continue;
                }
            };
            inst.references.push(Reference {
                property: slot.clone(),
                target: id.clone(),
                external: leaves_dataset(schema, anonymous_ids, &id),
            });
            push_slot_value(
                &mut inst.slot_values,
                &slot,
                InstanceValue::Reference {
                    target: id,
                    held,
                    written,
                },
            );
        }
    }
    inst.references
        .sort_by(|a, b| (&a.property, &a.target).cmp(&(&b.property, &b.target)));
    inst.slot_values.sort_by(|a, b| a.slot.cmp(&b.slot));
}

/// Whether `read`, a second definition of `existing`'s id, would lose
/// something if `existing` were kept. Restating a record is fine only when
/// nothing is lost: the same record authored identically in two places is
/// one entity referenced two ways. A different class, or values the kept
/// record does not carry, mean a second definition was discarded.
fn loses_content(existing: &Instance, read: &Instance) -> bool {
    let class_conflict = existing.types != read.types;
    let value_kept = |slot: &str, v: &InstanceValue| {
        existing
            .slot_values
            .iter()
            .find(|e| e.slot == slot)
            .is_some_and(|e| {
                e.values.iter().any(|kept| match (v, kept) {
                    // Containment vs citation is a spelling of the
                    // same edge, not a content difference.
                    (
                        InstanceValue::Reference { target: a, .. },
                        InstanceValue::Reference { target: b, .. },
                    ) => a == b,
                    _ => v == kept,
                })
            })
    };
    let content_lost = read
        .slot_values
        .iter()
        .any(|sv| sv.values.iter().any(|v| !value_kept(&sv.slot, v)));
    class_conflict || content_lost
}

/// How a record read on its own is named when it has no identifier.
const LONE_RECORD: &str = "(record)";

/// How the dataset itself is named in a finding about it, and the name of
/// a container that authors no identifier when its own fields are read.
pub(crate) const DATASET: &str = "(root)";

/// The place of `slot`'s value: on the record `holder`, or on a vessel
/// root, which has no id to place it under.
fn place_in(holder: Option<&str>, slot: &str) -> String {
    match holder {
        Some(holder) => format!("{holder}.{slot}"),
        None => slot.to_string(),
    }
}

/// Why a keyed entry of a class with no identifier or key loads without
/// its key, phrased to follow "entry `k` …".
fn keyless_reason(class: &str) -> String {
    format!(
        "is keyed, but `{class}` declares no identifier or key for the key to be; the \
         record loads without it — wrap records in a list"
    )
}

/// A collection entry that loaded no record — or loaded one without its
/// authored key — because it named no single class of the slot's range,
/// or its shape can never name one.
/// Kept on the set (not any record) so validation surfaces it whether or
/// not a container record emits: no collection entry vanishes silently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusableCollectionEntry {
    /// The record whose slot holds the entry; `None` when the collection
    /// sits on the dataset container (or a vessel root) itself.
    pub record: Option<String>,
    /// The slot holding the entry.
    pub slot: String,
    /// The dict key — the entry's would-be id — when the collection was
    /// spelled as a dict with a string or an integer key.
    pub key: Option<String>,
    /// Why the entry loaded nothing, phrased to follow "entry `k` …".
    pub reason: String,
}

/// Records authored inline at a slot LinkML reads as references only:
/// every class in its range carries an `identifier`, and the slot
/// declares neither `inlined` nor `inlined_as_list`
/// ([`is_inlined`](crate::linkml_resolve::is_inlined)). The records are
/// built all the same, so nothing is lost; validation reports the
/// mismatch once per record and slot, so a collection of inline records
/// is one finding rather than one per entry. A class with no identifier,
/// or with only a `key`, can be held nowhere but inline, so a slot ranged
/// on one never appears here.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UndeclaredInlining {
    /// The record whose slot holds the inline records: the dataset
    /// container's authored id when the slot is one of its collections,
    /// or `None` for a container with no id of its own.
    pub record: Option<String>,
    pub slot: String,
    /// The slot's declared class range(s), as the message names them.
    pub ranges: Vec<String>,
    /// How many records were authored inline at this slot.
    pub count: usize,
    /// Whether the slot is multivalued, which decides which declaration
    /// would make the shape legal.
    pub multivalued: bool,
    /// The slot's own `inlined` declaration, so a message can say
    /// `inlined: false` when that is what was written.
    pub inlined: Option<bool>,
}

/// A flat, id-keyed A-box. Deterministic: instances are sorted by `id`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InstanceSet {
    pub instances: Vec<Instance>,
    /// Identifiers claimed by more than one top-level (collection) record —
    /// the reader dedupes records by id for display, so a validator reads
    /// duplicates here rather than seeing the extra records. Sorted, each id
    /// listed once. Empty for readers that don't track it (e.g. OWL).
    pub duplicate_ids: Vec<String>,
    /// Records whose bare values could not expand: the slot's
    /// `expand_against` declaration names a base slot the record
    /// supplies no single string value for. Values stay as authored;
    /// validation reports each gap. Sorted, each once.
    pub expansion_gaps: Vec<ExpansionGap>,
    /// Fields present in the data that the record's class doesn't declare.
    /// String-keyed ones are **not** dropped — they render and emit as
    /// properties minted in the schema's namespace — while a non-string
    /// key (`key_kind: Some`) can name no slot, so its value is the one
    /// thing here that was discarded. Sorted, each finding once.
    /// Empty for readers that don't track it (e.g. OWL).
    pub undeclared_fields: Vec<UndeclaredField>,
    /// The `tree_root` container's own scalar values — a data file's
    /// top-level `title:` / `description:` and the like, describing the
    /// dataset itself rather than any record. In the data file's order.
    /// Empty for readers without a container (e.g. OWL).
    pub metadata: Vec<(String, String)>,
    /// References pointing outside this dataset, kept visible rather than
    /// silently unchecked. Sorted.
    pub external_references: Vec<ExternalReference>,
    /// The `tree_root` class this dataset was read against, when one was
    /// chosen. `None` for a schema with no root, or when the choice was
    /// ambiguous — see `root_candidates`.
    pub root: Option<String>,
    /// The id of the emitted dataset-container record itself, when the
    /// chosen root declares an identifier. Its collection-slot edges are
    /// marked held (containment by role), so citation-oriented consumers
    /// need no special case for it.
    pub root_record: Option<String>,
    /// The fields of a container that authors no identifier, read as a
    /// record named `(root)`: it is no record of the dataset and nothing
    /// emits it, but validation checks it as it checks any record. `None`
    /// when the container is a record (`root_record`) or there is none.
    pub vessel: Option<Instance>,
    /// Inline copies of a record within that record, each named by where
    /// it sits (`p1.sender`): the record itself is cited there, and nothing
    /// emits a copy, but validation checks each as it checks any record.
    pub copies: Vec<Instance>,
    /// Container-collection entries that loaded no record, with why —
    /// reported by validation so the entries stay visible even when no
    /// container record exists to carry them. Empty for readers that
    /// don't track it (e.g. OWL).
    pub unusable_collection_entries: Vec<UnusableCollectionEntry>,
    /// Slots whose records were authored inline where the schema declares
    /// references — reported by validation; the records themselves load.
    /// Sorted, one per record and slot. Empty for readers without
    /// authored shapes to judge (e.g. OWL).
    pub undeclared_inlinings: Vec<UndeclaredInlining>,
    /// The container's authored id when it collides with a record's id.
    /// No container is emitted then — attaching its edges to that record
    /// would mislabel an ordinary record as the container — and without a
    /// container, key-scoped records mint unscoped. Distinct from
    /// `duplicate_ids` so a caller can tell this degraded state from a
    /// legitimately vessel-rooted dataset.
    pub root_collision: Option<String>,
    /// When a schema declares several `tree_root` classes and the data
    /// conforms to none of them, or to more than one equally well: the
    /// candidates, for a caller to report. `None` when there was nothing to
    /// choose between.
    pub root_candidates: Option<Vec<String>>,
}

/// A field the data carries that its record's class never declared.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UndeclaredField {
    /// The record carrying it.
    pub record: String,
    /// The class that doesn't declare it.
    pub class: String,
    /// The field name as written in the data.
    pub field: String,
    /// `Some` when the field's key is not a string — such a field cannot
    /// name a slot, so unlike an ordinary undeclared field its value is
    /// dropped. `None` for a string-keyed undeclared field, which is
    /// kept and emitted as an undeclared property.
    pub key_kind: Option<KeyKind>,
}

/// What kind of non-string key a field had, deciding the remedy the
/// report can honestly offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeyKind {
    /// A number or boolean: `field` shows its exact display, and quoting
    /// it makes it a string.
    Quotable,
    /// A mapping, sequence, or null: nothing quotable exists, and
    /// `field` carries a kind phrase rather than an authored key.
    Unquotable,
}

impl InstanceSet {
    /// Every record a check reads: the fields of a container that is no
    /// record (`vessel`) first, as `(root)` sorts first, then the records,
    /// then the inline copies of a record within itself.
    pub fn checked_records(&self) -> impl Iterator<Item = &Instance> {
        self.vessel
            .iter()
            .chain(&self.instances)
            .chain(&self.copies)
    }

    pub fn is_empty(&self) -> bool {
        self.instances.is_empty()
    }

    /// Build from the `panschema:individual*` annotations the OWL reader
    /// emits (a worked example authored as `owl:NamedIndividual`s). An
    /// object-valued assertion — whose value is a known individual's IRI —
    /// becomes a typed [`Reference`]; a literal-valued one becomes a literal
    /// assertion.
    pub fn from_owl_annotations(schema: &SchemaDefinition) -> Self {
        use std::collections::HashMap;

        let Some(ids_csv) = schema.annotations.get_str("panschema:individuals") else {
            return Self::default();
        };
        let ids: Vec<&str> = ids_csv
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();

        // IRI → instance id, so an object assertion (value = target IRI)
        // resolves to the target instance.
        let mut iri_to_id: HashMap<&str, &str> = HashMap::new();
        for id in &ids {
            if let Some(iri) = schema
                .annotations
                .get_str(&format!("panschema:individual:{id}:_iri"))
            {
                iri_to_id.insert(iri, id);
            }
        }

        let mut instances = Vec::new();
        for id in &ids {
            let label = schema
                .annotations
                .get_str(&format!("panschema:individual:{id}:_label"))
                .map(String::from)
                .unwrap_or_else(|| capitalize_first(id));

            let types: Vec<String> = schema
                .annotations
                .get_str(&format!("panschema:individual:{id}"))
                .map(|csv| {
                    csv.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(local_name)
                        .filter(|tid| schema.classes.contains_key(*tid))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();

            let prefix = format!("panschema:individual:{id}:");
            let mut literals: Vec<(String, String)> = Vec::new();
            let mut references: Vec<Reference> = Vec::new();
            for (key, value) in &schema.annotations {
                let Some(prop) = key.strip_prefix(&prefix) else {
                    continue;
                };
                // Skip reserved sub-keys (`_iri`/`_label`/`_comment`) and the
                // per-property `:_label` companion keys.
                if prop.starts_with('_') || prop.ends_with(":_label") {
                    continue;
                }
                // Every `panschema:individual:*` value the OWL reader writes
                // is a string; a structured value under one of these tags is
                // not an assertion this sub-language can read.
                let Some(value) = value.as_str() else {
                    continue;
                };
                let prop_label = schema
                    .annotations
                    .get_str(&format!("{key}:_label"))
                    .map(String::from)
                    .unwrap_or_else(|| schema.slot_display_label(prop));
                if let Some(target) = iri_to_id.get(value) {
                    references.push(Reference {
                        property: prop_label,
                        target: target.to_string(),
                        // Resolved against this schema's own individuals.
                        external: false,
                    });
                } else {
                    literals.push((prop_label, value.to_string()));
                }
            }
            literals.sort();
            references.sort_by(|a, b| (&a.property, &a.target).cmp(&(&b.property, &b.target)));

            let description = schema
                .annotations
                .get_str(&format!("panschema:individual:{id}:_comment"))
                .map(String::from);
            let (iri, uri_unresolved) = crate::linkml_resolve::resolve_node_uri(
                schema,
                schema
                    .annotations
                    .get_str(&format!("panschema:individual:{id}:_iri")),
            );

            instances.push(Instance {
                id: id.to_string(),
                iri,
                uri_unresolved,
                label,
                description,
                types,
                literals,
                references,
                // OWL-individual validation isn't a wired use case yet; the
                // display fields above suffice for the instance graph. See
                // ADR-008 ("uneven reader coverage").
                slot_values: Vec::new(),
                scope: None,
                anonymous: false,
            });
        }

        instances.sort_by(|a, b| a.id.cmp(&b.id));
        // The OWL individual list is a set of ids; uniqueness tracking is a
        // LinkML-data concern (see ADR-008 "uneven reader coverage").
        Self {
            instances,
            duplicate_ids: Vec::new(),
            expansion_gaps: Vec::new(),
            undeclared_fields: Vec::new(),
            undeclared_inlinings: Vec::new(),
            metadata: Vec::new(),
            external_references: Vec::new(),
            root: None,
            root_record: None,
            vessel: None,
            copies: Vec::new(),
            root_collision: None,
            root_candidates: None,
            unusable_collection_entries: Vec::new(),
        }
    }

    /// Build from a LinkML **instance-data file**: a `tree_root` container
    /// object whose slots are typed collections of records conforming to the
    /// schema. Each collection slot's items become records of that slot's
    /// range class; a record's identifier is its `identifier`-slot value or,
    /// for an identifier-keyed collection, its map key. Within a record a
    /// type/enum-ranged value is a literal, and a class-ranged value is a
    /// typed [`Reference`] — a scalar referencing another instance by id (a
    /// graph edge), or an inlined mapping becoming its own nested record plus
    /// an edge to it. Handles both list and identifier-keyed-dict collections.
    pub fn from_linkml_data(schema: &SchemaDefinition, data: &serde_norway::Value) -> Self {
        let Some(container) = data.as_mapping() else {
            return Self::default();
        };
        let (root_name, root) = match select_tree_root(schema, container) {
            RootSelection::None => return Self::default(),
            RootSelection::Ambiguous(candidates) => {
                return Self {
                    root_candidates: Some(candidates),
                    ..Self::default()
                };
            }
            RootSelection::Chosen(name) => match schema.classes.get_key_value(&name) {
                Some(pair) => pair,
                None => return Self::default(),
            },
        };
        // Resolved with provenance so each slot's induced range is available,
        // exactly as record building does below: an `any_of` union carries
        // its range targets there, not in the scalar `range:`.
        let root_resolved =
            crate::linkml_resolve::resolve_effective_slots_with_provenance(root, schema);

        let mut metadata: Vec<(String, String)> = Vec::new();
        let mut loader = LinkmlLoader::new(schema);
        // The container's authored identifier value, when its declared
        // identifier slot carries one — decided up front because it names
        // the container in findings, routes union-ranged container slots
        // below, and later gates whether a container record emits.
        let authored_root_id: Option<String> = root_resolved
            .iter()
            .find(|(_, rs)| rs.definition.identifier)
            .and_then(|(name, _)| container.get(serde_norway::Value::String(name.clone())))
            .and_then(scalar_value)
            .map(|s| scalar_to_display(&s));
        let authored_identifier = authored_root_id.is_some();
        // How findings about the container name it.
        let root_in_findings = authored_root_id.as_deref().unwrap_or(DATASET);
        // What each class-ranged container slot carried, so the container
        // can reference those records under that slot's name.
        let mut contained: Vec<ContainedSlot> = Vec::new();
        // The root's own non-collection fields, read by the normal record
        // builder rather than reimplementing id/label/scalar handling.
        let mut root_fields = serde_norway::Mapping::new();

        // The root's own expansion declarations govern its metadata card
        // exactly as its record view. Reading the root's fields as a record
        // below owns gap reporting, so the metadata reports nothing.
        let mut root_frame =
            loader.expand_frame(root_in_findings, container, &root_resolved, None, None);
        // A container that is a record can hold a copy of itself, as any
        // record can (`conformance/probe_inlined_self.py`).
        if authored_identifier {
            root_frame.copyable = Some(root_name.clone());
        }
        loader.expand_scope.push(root_frame);
        let root_expansions = loader.expansions.clone();
        let root_types = [root_name.to_string()];
        let expand_root = |slot_name: &str, scalar: ScalarValue| -> ScalarValue {
            match (root_expansions.governing(&root_types, slot_name), scalar) {
                (Some(base_slot), ScalarValue::String(bare))
                    if !bare.is_empty() && !bare.contains(':') =>
                {
                    match base_from_mapping(container, base_slot, None, None) {
                        OwnBase::Value(base) => ScalarValue::String(format!("{base}{bare}")),
                        _ => ScalarValue::String(bare),
                    }
                }
                (_, scalar) => scalar,
            }
        };
        for (key, value) in container {
            let Some(slot_name) = key.as_str() else {
                loader.note_non_string_key(root_in_findings.to_string(), root_name, key);
                continue;
            };
            let Some(resolved) = root_resolved.get(slot_name) else {
                // An undeclared string field is kept and reported exactly
                // as on any record: the replayed container carries it.
                root_fields.insert(key.clone(), value.clone());
                continue;
            };
            let slot = &resolved.definition;
            // A slot set to null is absent, as on any record; a type
            // designator replays so `build_record` can report it.
            if value.is_null() && !slot.designates_type {
                continue;
            }
            // A slot with no range (none declared, none defaulted at load)
            // is still a scalar for metadata purposes — skipping it would
            // drop both the root's id and any such scalar from the metadata.
            let ranges = resolved.effective_ranges().to_vec();
            let (class_targets, all_classes) = class_targets_of(schema, &ranges);
            // Class-ranged container slots hold instance records; the
            // container's scalar attributes (a catalog title, a
            // description) describe the dataset itself and surface as its
            // metadata rather than vanishing. Each replays through the
            // record builder like any record's values, so a value outside
            // its range is reported; a list shows in the metadata as the
            // joined list when every element is a scalar.
            let multivalued = crate::linkml_resolve::effective_cardinality(slot).multivalued;
            loader.place = place_in(authored_root_id.as_deref(), slot_name);
            let collection = is_record_collection(multivalued, &class_targets, all_classes);
            let union = !collection && class_targets.len() > 1;
            let mixed = !class_targets.is_empty() && !all_classes;
            let refused_shape = misshapen(value, multivalued, || collection).is_some();
            if mixed || refused_shape || (union && authored_identifier) {
                // Read with the container's own fields, the authored keys
                // choosing each value's member per record-level rules: on a
                // container that is a record, wherever a range mixing
                // classes with types could hold a literal, and for a value
                // whose list shape the slot refuses.
                root_fields.insert(key.clone(), value.clone());
            } else if !class_targets.is_empty() {
                let expanded_storage;
                let value: &serde_norway::Value = match loader.expand_root_class_value(
                    root_name,
                    slot_name,
                    resolved,
                    container,
                    value,
                    root_in_findings,
                ) {
                    Some(expanded) => {
                        expanded_storage = expanded;
                        &expanded_storage
                    }
                    None => value,
                };
                let ids = if collection {
                    // A collection holds its records by role, however each
                    // entry is spelled; a union of classes chooses each
                    // entry's member individually.
                    loader.collect_collection(
                        slot_name,
                        slot,
                        &authored_root_id,
                        &class_targets,
                        value,
                    )
                } else if union {
                    // A container that is no record holds these as it holds
                    // its collections' records: top-level, not read as
                    // records nested in its own fields.
                    loader.collect_union_records(slot_name, slot, &class_targets, value)
                } else {
                    // Single-valued: the collection arm took every
                    // multivalued shape.
                    loader.collect_single(
                        slot_name,
                        slot,
                        &authored_root_id,
                        class_targets[0],
                        value,
                    )
                };
                contained.push(ContainedSlot {
                    slot: slot_name.to_string(),
                    unusable: authored_entries(value, collection).saturating_sub(ids.len()),
                    ids,
                });
            } else {
                let display = match value {
                    serde_norway::Value::Sequence(items) => items
                        .iter()
                        .map(|item| {
                            scalar_value(item)
                                .map(|scalar| scalar_to_display(&expand_root(slot_name, scalar)))
                        })
                        .collect::<Option<Vec<_>>>()
                        .filter(|shown| !shown.is_empty())
                        .map(|shown| shown.join(", ")),
                    other => scalar_value(other)
                        .map(|scalar| scalar_to_display(&expand_root(slot_name, scalar))),
                };
                if let Some(display) = display {
                    metadata.push((slot_name.to_string(), display));
                }
                root_fields.insert(key.clone(), value.clone());
            }
        }

        // A container that declares an identifier *and authors a value for
        // it* is a domain individual — an `Enterprise`, not wine's catalogue
        // vessel — so it emits as a record in its own right, referencing
        // what it contains. A vessel has no identifier and stays unemitted;
        // so does a container that leaves its declared identifier blank,
        // since building it anyway would fabricate an id that shifts with
        // the instance count, and every key-scoped IRI with it.
        let mut emitted_root_id: Option<String> = None;
        let mut root_collision: Option<String> = None;
        let mut vessel = None;
        // The container's frame served what it holds; it is not its own
        // container, nor a copy of itself.
        loader.expand_scope.pop();
        let root_value = serde_norway::Value::Mapping(root_fields);
        if !authored_identifier {
            // LinkML checks the container's fields whether or not it is a
            // record (`conformance/probe_vessel_fields.py`), so they are read
            // as one, kept apart from the records it holds.
            if let Some(mut fields) = loader.read_record(root_name, None, &root_value, true) {
                attach_contained(schema, &loader.anonymous_ids, &mut fields, contained);
                vessel = Some(fields);
            }
        } else {
            match loader.build_record(root_name, None, &root_value) {
                // The container's id is already some record's id. Attaching
                // the container's edges to that record would silently make
                // an ordinary record the dataset container, so report the
                // collision and emit no container at all.
                Some((root_id, false)) => {
                    loader.note_duplicate_id(root_id.clone());
                    root_collision = Some(root_id);
                }
                Some((root_id, true)) => {
                    if let Some(inst) = loader.instances.iter_mut().find(|i| i.id == root_id) {
                        attach_contained(schema, &loader.anonymous_ids, inst, contained);
                    }
                    emitted_root_id = Some(root_id);
                }
                None => {}
            }
        }
        // The root individual is the scope, and a record identified by a
        // `key` slot — unique within its container, per LinkML — mints
        // beneath it, so the same key in two datasets is two individuals. A
        // record identified by `identifier` claims global uniqueness and
        // mints unscoped in the schema namespace, so the same id anywhere is
        // one individual. A vessel root yields no scope at all.
        if let Some(root_id) = &emitted_root_id
            && let Some(root_inst) = loader.instances.iter().find(|i| &i.id == root_id)
            && let Some(scope) = instance_iri_string(schema, root_inst)
        {
            // Read from the same cached slots `build_record` named each
            // record from, so a record is scoped by the slot that named it.
            let classes: std::collections::BTreeSet<String> = loader
                .instances
                .iter()
                .filter_map(|inst| inst.types.first().cloned())
                .collect();
            let named_by_key: std::collections::BTreeSet<String> = classes
                .into_iter()
                .filter(|class_name| {
                    loader
                        .id_slot(class_name)
                        .is_some_and(|(_, identifier)| !identifier)
                })
                .collect();
            for inst in &mut loader.instances {
                let keyed = inst
                    .types
                    .first()
                    .is_some_and(|class_name| named_by_key.contains(class_name));
                // A record that omits its key is named by its place, which
                // is nothing to mint beneath the root.
                if keyed && !inst.anonymous && &inst.id != root_id {
                    inst.scope = Some(scope.clone());
                }
            }
        }

        Self {
            metadata,
            root: Some(root_name.clone()),
            root_record: emitted_root_id,
            vessel,
            root_collision,
            ..loader.into_set()
        }
    }

    /// Read one record of `class`, and the records inlined in it, with no
    /// dataset around it: no `tree_root` is chosen and nothing is scoped
    /// beneath a container. A record with no identifier is named
    /// `(record)`.
    pub(crate) fn from_record(
        schema: &SchemaDefinition,
        class: &str,
        record: &serde_norway::Value,
    ) -> Self {
        let mut loader = LinkmlLoader::new(schema);
        loader.place = LONE_RECORD.to_string();
        loader.outside_bases = loader.bases_holders_state(class);
        loader.build_record(class, None, record);
        loader.into_set()
    }

    /// A human-readable account of the references that leave this dataset,
    /// naming at most `listed` of them, sorted by referrer id as text (so
    /// `d10` precedes `d2`), and counting the rest, or `None` when none
    /// leave.
    ///
    /// These edges cannot be resolved here — their targets are records of
    /// another graph — so the count is what keeps an unresolvable one from
    /// passing as a silently unchecked link. A dataset written ahead of
    /// its target graph can carry dozens, where the full list is noise
    /// until something resolves them, hence the limit.
    pub fn external_reference_summary(&self, listed: usize) -> Option<String> {
        if self.external_references.is_empty() {
            return None;
        }
        let mut out = format!(
            "{} cross-graph reference(s) leave this dataset and are not checked here:",
            self.external_references.len()
        );
        for r in self.external_references.iter().take(listed) {
            out.push_str(&format!(
                "\n  `{}` references `{}` via `{}`",
                r.referrer, r.target, r.property
            ));
        }
        let unlisted = self.external_references.len().saturating_sub(listed);
        if unlisted > 0 {
            out.push_str(&format!("\n  … and {unlisted} more"));
        }
        Some(out)
    }
}

/// Which `tree_root` a data file was read against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootSelection {
    /// The schema declares no `tree_root`, so there is nothing to read.
    None,
    /// One root was chosen, by name.
    Chosen(String),
    /// Several roots exist and the data distinguishes none of them — it
    /// conforms to no root, or to two equally well. The candidates, sorted.
    Ambiguous(Vec<String>),
}

/// How many of a dataset's top-level keys name a slot of the container
/// `class`.
pub(crate) fn container_slots_named(
    class: &crate::linkml::ClassDefinition,
    schema: &SchemaDefinition,
    container: &serde_norway::Mapping,
) -> usize {
    let slots = crate::linkml_resolve::resolve_effective_slots(class, schema);
    container
        .keys()
        .filter_map(serde_norway::Value::as_str)
        .filter(|key| slots.contains_key(*key))
        .count()
}

/// Whether `container` gives one of `class`'s record collections nothing:
/// a slot ranged on a class, set to an empty list, an empty mapping, or
/// null.
pub(crate) fn names_an_empty_collection(
    class: &crate::linkml::ClassDefinition,
    schema: &SchemaDefinition,
    container: &serde_norway::Mapping,
) -> bool {
    let slots = crate::linkml_resolve::resolve_effective_slots(class, schema);
    container.iter().any(|(key, value)| {
        let ranges_on_a_class = key
            .as_str()
            .and_then(|key| slots.get(key))
            .and_then(|slot| slot.range.as_deref())
            .is_some_and(|range| schema.classes.contains_key(range));
        ranges_on_a_class
            && match value {
                serde_norway::Value::Null => true,
                serde_norway::Value::Sequence(items) => items.is_empty(),
                serde_norway::Value::Mapping(entries) => entries.is_empty(),
                _ => false,
            }
    })
}

/// Choose the `tree_root` a data file conforms to.
///
/// A schema with one root always yields it, whatever the file holds — a
/// container key the root does not declare has always been skipped rather
/// than being fatal, and that stays true.
///
/// With several roots, the file's own top-level keys decide: the root that
/// declares the most of them wins. A schema whose roots hold disjoint
/// collections — an estate's deployments against a catalogue's providers —
/// is decided by the first key either way. Nothing is written into the data
/// and no configuration is consulted, so a dataset stays portable.
///
/// A tie is **not** broken. Picking the alphabetically-first root and reading
/// on is the bug this replaces: a catalogue read against an estate root
/// yields a plausible, wrong, near-empty dataset.
pub fn select_tree_root(
    schema: &SchemaDefinition,
    container: &serde_norway::Mapping,
) -> RootSelection {
    let roots: Vec<(&String, &crate::linkml::ClassDefinition)> =
        schema.classes.iter().filter(|(_, c)| c.tree_root).collect();
    match roots.as_slice() {
        [] => return RootSelection::None,
        [(name, _)] => return RootSelection::Chosen((*name).clone()),
        _ => {}
    }

    let scored: Vec<(usize, &String)> = roots
        .iter()
        .map(|(name, class)| (container_slots_named(class, schema, container), *name))
        .collect();
    match unique_best_scored(&scored) {
        Some(name) => RootSelection::Chosen((*name).clone()),
        None => {
            let mut candidates: Vec<String> =
                roots.iter().map(|(name, _)| (*name).clone()).collect();
            candidates.sort();
            RootSelection::Ambiguous(candidates)
        }
    }
}

/// The candidate scoring strictly highest — the one rule for letting
/// authored keys choose a class, shared by dataset-root selection and
/// inline-union disambiguation. Callers pass two or more candidates, so a
/// field where nothing matched is a tie and yields `None`.
fn unique_best_scored<T>(scored: &[(usize, T)]) -> Option<&T> {
    let best = scored.iter().map(|(score, _)| *score).max()?;
    let mut winners = scored.iter().filter(|(score, _)| *score == best);
    match (winners.next(), winners.next()) {
        (Some((_, one)), None) => Some(one),
        _ => None,
    }
}

/// The deduplicated class targets among `ranges` — repeated branches
/// naming one class are one candidate — and whether every range is a
/// class, computed one way at every depth.
fn class_targets_of<'r>(
    schema: &SchemaDefinition,
    ranges: &'r [String],
) -> (Vec<&'r String>, bool) {
    let all_classes = !ranges.is_empty() && ranges.iter().all(|r| schema.classes.contains_key(r));
    let mut targets: Vec<&String> = ranges
        .iter()
        .filter(|r| schema.classes.contains_key(*r))
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    targets.retain(|c| seen.insert(c.as_str()));
    (targets, all_classes)
}

/// Whether a slot's value holds a collection of records: effectively
/// multivalued, ranging over one class or a union made only of classes.
/// A union mixing classes with types falls to record-level rules — a
/// scalar there could legitimately be a literal.
fn is_record_collection(multivalued: bool, class_targets: &[&String], all_classes: bool) -> bool {
    multivalued && (class_targets.len() == 1 || all_classes)
}

/// Walks a LinkML instance-data tree, accumulating typed records.
/// Deduplicates by id so an instance that appears both inline and in a
/// collection is emitted once.
struct LinkmlLoader<'a> {
    schema: &'a SchemaDefinition,
    instances: Vec<Instance>,
    seen: std::collections::HashSet<String>,
    /// Ids of top-level (collection) records, to detect a second record
    /// claiming an identifier already used by another.
    top_level_seen: std::collections::HashSet<String>,
    duplicate_ids: Vec<String>,
    undeclared_fields: Vec<UndeclaredField>,
    /// The schema's `expand_against` declarations, read once per dataset.
    expansions: crate::diagnostics::ExpansionBindings,
    expansion_gaps: Vec<ExpansionGap>,
    /// The declared base-slot names, computed once — frames snapshot
    /// only these, so a record supplying none carries an empty frame
    /// for free.
    expand_base_names: std::collections::BTreeSet<String>,
    /// Expansion frames of the records containing the one being built,
    /// outermost first — a record that supplies no base of its own
    /// resolves it from the nearest containing record that does.
    expand_scope: Vec<ExpandFrame>,
    /// Each class's effective slots, resolved with provenance once per
    /// dataset — record building and every per-class fact (key matching,
    /// SimpleDict admission, the type designator) project from this one
    /// map, and the full inheritance walk is too costly to repeat per
    /// record. `Rc` so a caller can hold the map across `&mut self` work.
    effective_slots_by_class: std::collections::BTreeMap<
        String,
        std::rc::Rc<std::collections::BTreeMap<String, crate::linkml_resolve::ResolvedSlot>>,
    >,
    /// Collection entries that loaded no record, carried to the set.
    unusable_entries: Vec<UnusableCollectionEntry>,
    /// Inline records at reference-declared slots, keyed by record and
    /// slot with a running count, carried to the set in key order.
    undeclared_inlinings: std::collections::BTreeMap<(Option<String>, String), UndeclaredInlining>,
    /// Copies of a record inlined inside that record, each with where it
    /// sits, kept until that record loads so what they restate can be
    /// checked against it.
    self_copies: Vec<(String, Instance)>,
    /// Those copies once checked, each named by where it sits.
    checked_copies: Vec<Instance>,
    /// The id of the record whose fields are being ingested, so a finding
    /// raised below it can name its holder; `None` between records (a
    /// collection on the dataset container) and while the fields of a
    /// container that is no record are read.
    current_holder: Option<String>,
    /// Where the value being read sits in the data: the id of the record
    /// holding it (none under a vessel root), the slot, then `[n]` for
    /// entry `n` of a list or a dict. A record the data gives no
    /// identifier is named by it.
    place: String,
    /// The ids of the records named by their place.
    anonymous_ids: std::collections::HashSet<String>,
    /// Per class, the classes its type designator may name — itself and
    /// its `is_a` descendants — built once for the IRI/CURIE spellings;
    /// bare names answer without it.
    family_by_class: std::collections::BTreeMap<String, Vec<String>>,
    /// When the records being read were sent without the records that
    /// hold them, the bases a holder could state, each unknown here
    /// rather than missing.
    outside_bases: std::collections::BTreeSet<String>,
}

impl<'a> LinkmlLoader<'a> {
    fn new(schema: &'a SchemaDefinition) -> Self {
        let expansions = crate::diagnostics::expansion_bindings(schema);
        let expand_base_names: std::collections::BTreeSet<String> = expansions
            .by_slot
            .values()
            .flat_map(|scoped| scoped.schema_wide.iter().chain(scoped.by_class.values()))
            .cloned()
            .collect();
        Self {
            schema,
            instances: Vec::new(),
            seen: std::collections::HashSet::new(),
            top_level_seen: std::collections::HashSet::new(),
            duplicate_ids: Vec::new(),
            undeclared_fields: Vec::new(),
            expansions,
            expansion_gaps: Vec::new(),
            expand_base_names,
            expand_scope: Vec::new(),
            effective_slots_by_class: std::collections::BTreeMap::new(),
            unusable_entries: Vec::new(),
            undeclared_inlinings: std::collections::BTreeMap::new(),
            self_copies: Vec::new(),
            checked_copies: Vec::new(),
            current_holder: None,
            place: String::new(),
            anonymous_ids: std::collections::HashSet::new(),
            family_by_class: std::collections::BTreeMap::new(),
            outside_bases: std::collections::BTreeSet::new(),
        }
    }

    /// The records read so far as a set, sorted, with no container facts.
    fn into_set(mut self) -> InstanceSet {
        self.instances.sort_by(|a, b| a.id.cmp(&b.id));
        self.duplicate_ids.sort();
        self.undeclared_fields.sort();
        self.undeclared_fields.dedup();
        self.expansion_gaps.sort();
        self.expansion_gaps.dedup();
        // A container that is no record emits no edge, so none of its
        // references leaves the dataset's graph.
        let mut external_references: Vec<ExternalReference> = self
            .instances
            .iter()
            .flat_map(|inst| {
                inst.references
                    .iter()
                    .filter(|r| r.external)
                    .map(|r| ExternalReference {
                        referrer: inst.id.clone(),
                        property: r.property.clone(),
                        target: r.target.clone(),
                    })
            })
            .collect();
        external_references.sort();
        external_references.dedup();
        InstanceSet {
            instances: self.instances,
            copies: self.checked_copies,
            duplicate_ids: self.duplicate_ids,
            undeclared_fields: self.undeclared_fields,
            expansion_gaps: self.expansion_gaps,
            external_references,
            unusable_collection_entries: self.unusable_entries,
            undeclared_inlinings: self.undeclared_inlinings.into_values().collect(),
            ..InstanceSet::default()
        }
    }

    /// Read entry `index` of the value being read (a list, or a dict in
    /// the order it was written), with `self.place` naming that entry for
    /// as long as `read` runs.
    fn at_entry<T>(&mut self, index: usize, read: impl FnOnce(&mut Self) -> T) -> T {
        use std::fmt::Write as _;
        let outer = self.place.len();
        let _ = write!(self.place, "[{index}]");
        let out = read(self);
        self.place.truncate(outer);
        out
    }

    /// The record a finding about the field being read names: its holder,
    /// or the dataset when the container that is no record holds it.
    fn holder_in_findings(&self) -> String {
        self.current_holder
            .clone()
            .unwrap_or_else(|| DATASET.to_string())
    }

    fn leaves_dataset(&self, target: &str) -> bool {
        leaves_dataset(self.schema, &self.anonymous_ids, target)
    }

    /// The slot that names `class_name`'s records, and whether it is an
    /// `identifier` (unique everywhere) or only a `key` (unique within
    /// the dataset). `None` when the class declares neither.
    fn id_slot(&mut self, class_name: &str) -> Option<(String, bool)> {
        let slots = self.resolved_slots(class_name);
        crate::linkml_resolve::record_id_slot(slots.iter().map(|(name, rs)| (name, &rs.definition)))
            .map(|(name, slot)| (name.clone(), slot.identifier))
    }

    /// `class_name`'s effective slots with provenance, resolved once and
    /// cached; the returned handle stays valid across further loading.
    fn resolved_slots(
        &mut self,
        class_name: &str,
    ) -> std::rc::Rc<std::collections::BTreeMap<String, crate::linkml_resolve::ResolvedSlot>> {
        if !self.effective_slots_by_class.contains_key(class_name) {
            let slots = self
                .schema
                .classes
                .get(class_name)
                .map(|class| {
                    crate::linkml_resolve::resolve_effective_slots_with_provenance(
                        class,
                        self.schema,
                    )
                })
                .unwrap_or_default();
            self.effective_slots_by_class
                .insert(class_name.to_string(), std::rc::Rc::new(slots));
        }
        std::rc::Rc::clone(&self.effective_slots_by_class[class_name])
    }

    /// Whether an integer cites a record of `class_name`
    /// ([`cited_by_integer`](crate::linkml_resolve::cited_by_integer)), read
    /// from its cached slots.
    fn cited_by_integer(&mut self, class_name: &str) -> bool {
        let slots = self.resolved_slots(class_name);
        crate::linkml_resolve::cited_by_integer_in(
            slots.iter().map(|(name, rs)| (name, &rs.definition)),
            self.schema,
        )
    }

    /// The record a scalar at `slot_def`, a slot ranged only on
    /// `class_targets`, cites, and how it was written: a string by its text
    /// unless the slot declares inlining, and a number with no fractional
    /// part where the slot holds references and some class names its
    /// records by an integer, spelled as that record's identifier is. A
    /// union follows the slot's declaration as one class does. Any other
    /// scalar cites none. This is LinkML's reading
    /// (`conformance/probe_scalar_citations.py`) but at a class with only a
    /// key, where LinkML takes no string, and at an inlined union, where
    /// LinkML 1.12 takes ids and integers and its `main` branch does not.
    fn citation(
        &mut self,
        value: &serde_norway::Value,
        slot_def: &crate::linkml::SlotDefinition,
        class_targets: &[&String],
    ) -> Option<(String, ValueShape)> {
        match scalar_value(value)? {
            ScalarValue::String(text) if !crate::linkml_resolve::declares_inlining(slot_def) => {
                Some((text, ValueShape::String))
            }
            number @ (ScalarValue::Integer(_) | ScalarValue::Float(_))
                if is_integral(&number)
                    && self.declares_references_only(slot_def, class_targets)
                    && class_targets
                        .iter()
                        .any(|class| self.cited_by_integer(class)) =>
            {
                Some((scalar_to_display(&number), ValueShape::Number))
            }
            _ => None,
        }
    }

    /// The slot a compact SimpleDict entry fills for `class_name`
    /// ([`compact_dict_slot`](crate::linkml_resolve::compact_dict_slot)).
    fn simple_dict_slot(&mut self, class_name: &str) -> Option<String> {
        let slots = self.resolved_slots(class_name);
        crate::linkml_resolve::compact_dict_slot(
            slots.iter().map(|(name, rs)| (name, &rs.definition)),
        )
        .cloned()
    }

    /// The `designates_type` slot among `class_name`'s effective slots —
    /// the slot whose authored value names the record's class.
    fn designator_slot(&mut self, class_name: &str) -> Option<String> {
        let slots = self.resolved_slots(class_name);
        crate::linkml_resolve::designator_in(slots.iter().map(|(name, rs)| (name, &rs.definition)))
    }

    /// The `expand_against` bases a record holding a `class_name` record
    /// could state: those carried as scalars by a class
    /// [`inlining_holders`](crate::linkml_resolve::inlining_holders) names.
    fn bases_holders_state(&mut self, class_name: &str) -> std::collections::BTreeSet<String> {
        let mut bases = std::collections::BTreeSet::new();
        if self.expand_base_names.is_empty() {
            return bases;
        }
        for holder in crate::linkml_resolve::inlining_holders(self.schema, class_name) {
            let slots = self.resolved_slots(&holder);
            bases.extend(self.scalar_base_slots(&slots).cloned());
        }
        bases
    }

    /// Whether `slot_name` is an effective slot of `class_name`.
    fn class_carries(&mut self, class_name: &str, slot_name: &str) -> bool {
        self.resolved_slots(class_name).contains_key(slot_name)
    }

    /// How many of `keys` are effective slots of `class_name`.
    fn key_match_count(&mut self, class_name: &str, keys: &[&str]) -> usize {
        let slots = self.resolved_slots(class_name);
        keys.iter().filter(|k| slots.contains_key(**k)).count()
    }

    /// Root-container parity for a bound class-ranged slot: bare string
    /// entries expand (or gap) exactly as they would on a nested record,
    /// and inline mappings get the same per-record finding, before the
    /// collection machinery reads the value. `None` when nothing
    /// changed, so the caller keeps the authored value.
    fn expand_root_class_value(
        &mut self,
        root_class: &str,
        slot: &str,
        resolved_slot: &crate::linkml_resolve::ResolvedSlot,
        container: &serde_norway::Mapping,
        value: &serde_norway::Value,
        record: &str,
    ) -> Option<serde_norway::Value> {
        let base_slot = self
            .expansions
            .governing(&[root_class.to_string()], slot)?
            .clone();
        // The root is the outermost record: there is no containing record
        // left to consult, so absence is already the whole chain's answer.
        let resolved = match base_from_mapping(container, &base_slot, None, None) {
            OwnBase::Value(base) => Ok(base),
            OwnBase::Unusable(reason) => Err(NoBase::Unusable(reason)),
            OwnBase::Absent => Err(NoBase::Absent),
        };
        let expand = Some(ExpandBase {
            base_slot: base_slot.as_str(),
            supplied_by: None,
            resolved,
        });
        // A number expands where it cites a record, as a string does on a
        // record's slot.
        let (class_targets, _) = class_targets_of(self.schema, resolved_slot.effective_ranges());
        let expand_cited = |loader: &mut Self, item: &serde_norway::Value| {
            let (text, _) = loader.citation(item, &resolved_slot.definition, &class_targets)?;
            loader.expand_bare(expand, slot, record, &text, true)
        };
        match value {
            serde_norway::Value::String(_) | serde_norway::Value::Number(_) => {
                expand_cited(self, value).map(serde_norway::Value::String)
            }
            serde_norway::Value::Sequence(items) => {
                let mut out = Vec::with_capacity(items.len());
                let mut changed = false;
                for item in items {
                    match item {
                        serde_norway::Value::String(_) | serde_norway::Value::Number(_) => {
                            match expand_cited(self, item) {
                                Some(expanded) => {
                                    changed = true;
                                    out.push(serde_norway::Value::String(expanded));
                                }
                                None => out.push(item.clone()),
                            }
                        }
                        serde_norway::Value::Mapping(_) => {
                            self.note_expansion_gap(
                                record,
                                slot,
                                &base_slot,
                                ExpansionGapKind::InlineRecord,
                            );
                            out.push(item.clone());
                        }
                        other => out.push(other.clone()),
                    }
                }
                changed.then_some(serde_norway::Value::Sequence(out))
            }
            serde_norway::Value::Mapping(entries) => {
                if !entries.is_empty() {
                    self.note_expansion_gap(
                        record,
                        slot,
                        &base_slot,
                        ExpansionGapKind::InlineRecord,
                    );
                }
                None
            }
            _ => None,
        }
    }

    /// The `expand_against` base slots among `resolved` that carry a
    /// scalar, the only ones a record states a base through.
    fn scalar_base_slots<'s>(
        &'s self,
        resolved: &'s std::collections::BTreeMap<String, crate::linkml_resolve::ResolvedSlot>,
    ) -> impl Iterator<Item = &'s String> {
        self.expand_base_names.iter().filter(|name| {
            resolved.get(*name).is_some_and(|rs| {
                !rs.effective_ranges()
                    .iter()
                    .any(|r| self.schema.classes.contains_key(r))
            })
        })
    }

    /// Build one record's expansion frame: candidates for the declared
    /// base slots its resolved class view carries as scalars, with the
    /// dict-key identifier standing in exactly as it does for the
    /// record's own resolution.
    fn expand_frame(
        &self,
        record: &str,
        map: &serde_norway::Mapping,
        resolved: &std::collections::BTreeMap<String, crate::linkml_resolve::ResolvedSlot>,
        dict_key: Option<&str>,
        id_slot: Option<&str>,
    ) -> ExpandFrame {
        let mut bases = std::collections::BTreeMap::new();
        for name in self.scalar_base_slots(resolved) {
            match base_from_mapping(map, name, dict_key, id_slot) {
                OwnBase::Value(base) => {
                    bases.insert(name.clone(), Ok(base.to_string()));
                }
                OwnBase::Unusable(reason) => {
                    bases.insert(name.clone(), Err(reason));
                }
                OwnBase::Absent => {}
            }
        }
        ExpandFrame {
            record: record.to_string(),
            bases,
            copyable: None,
        }
    }

    /// The nearest containing record's candidate for `base_slot` — and
    /// its id, so the finding can name it — skipping the record
    /// currently being built (whose own mapping was already consulted).
    fn containing_base(&self, base_slot: &str) -> Option<(String, Result<String, &'static str>)> {
        self.expand_scope.iter().rev().skip(1).find_map(|frame| {
            frame
                .bases
                .get(base_slot)
                .map(|candidate| (frame.record.clone(), candidate.clone()))
        })
    }

    fn note_expansion_gap(
        &mut self,
        record: &str,
        slot: &str,
        base_slot: &str,
        kind: ExpansionGapKind,
    ) {
        self.expansion_gaps.push(ExpansionGap {
            record: record.to_string(),
            slot: slot.to_string(),
            base_slot: base_slot.to_string(),
            kind,
            supplied_by: None,
        });
    }

    /// Record a gap whose base came through the containment walk: the
    /// finding carries the supplying record's id.
    fn note_supplied_gap(
        &mut self,
        record: &str,
        slot: &str,
        expand: ExpandBase,
        kind: ExpansionGapKind,
    ) {
        self.expansion_gaps.push(ExpansionGap {
            record: record.to_string(),
            slot: slot.to_string(),
            base_slot: expand.base_slot.to_string(),
            kind,
            supplied_by: expand.supplied_by.map(str::to_string),
        });
    }

    /// Expand one bare value against the record's base, or record why it
    /// could not be — the one definition of "bare" (non-empty, carrying
    /// no `:`; an undeclared-prefix CURIE stays as authored and surfaces
    /// through the resolution checks) and of the gap. `require_external`
    /// is the class-ranged contract: an expansion that does not read as
    /// an external IRI would hand the dangling check a name the author
    /// never wrote, so it gaps and the value stays as authored.
    fn expand_bare(
        &mut self,
        expand: Option<ExpandBase>,
        slot: &str,
        record: &str,
        text: &str,
        require_external: bool,
    ) -> Option<String> {
        let expand = expand?;
        if text.is_empty() || text.contains(':') {
            return None;
        }
        match expand.resolved {
            // A lone record's holders are not in hand, so the base they
            // may state is unknown rather than missing.
            Err(NoBase::Absent) if self.outside_bases.contains(expand.base_slot) => None,
            Err(no_base) => {
                self.note_supplied_gap(
                    record,
                    slot,
                    expand,
                    ExpansionGapKind::UnusableBase(no_base.reason()),
                );
                None
            }
            Ok(base) => {
                let expanded = format!("{base}{text}");
                if require_external && !points_outside_dataset(self.schema, &expanded) {
                    self.note_supplied_gap(
                        record,
                        slot,
                        expand,
                        ExpansionGapKind::UnusableBase("a base that does not form an absolute IRI"),
                    );
                    None
                } else {
                    Some(expanded)
                }
            }
        }
    }

    /// Report a field key that is not a string: it can name no slot, so
    /// its value is dropped — unlike a kept undeclared property.
    fn note_non_string_key(&mut self, record: String, class: &str, key: &serde_norway::Value) {
        let (field, kind) = match key {
            serde_norway::Value::Number(n) => (n.to_string(), KeyKind::Quotable),
            serde_norway::Value::Bool(b) => (b.to_string(), KeyKind::Quotable),
            other => (yaml_shape(other).to_string(), KeyKind::Unquotable),
        };
        self.undeclared_fields.push(UndeclaredField {
            record,
            class: class.to_string(),
            field,
            key_kind: Some(kind),
        });
    }

    /// The class of the record, when its type designator names one in
    /// `class_name`'s family — itself or an `is_a` descendant, by name,
    /// IRI, or CURIE, exactly as at a union. `None` leaves the declared
    /// class standing: a value naming no family member (or several,
    /// through a shared IRI) is a conformance question, not a loading
    /// one. Naming the class itself is a harmless self-redirect.
    fn designated_subclass(
        &mut self,
        class_name: &str,
        map: &serde_norway::Mapping,
    ) -> Option<String> {
        let key = self.designator_slot(class_name)?;
        let authored = map.get(key.as_str())?.as_str()?;
        let schema = self.schema;
        // The dominant spelling — a bare class name — answers with one
        // chain walk, no family scan. The class naming itself resolves to
        // a self-redirect, which changes nothing downstream.
        if schema.classes.contains_key(authored) {
            return crate::linkml_resolve::class_satisfies(schema, authored, class_name)
                .then(|| authored.to_string());
        }
        let candidates: Vec<&String> = self.family(class_name).iter().collect();
        match crate::linkml_resolve::class_named_by(schema, &candidates, authored) {
            crate::linkml_resolve::ClassMatch::One(name) => Some(name.to_string()),
            _ => None,
        }
    }

    /// The classes `class_name`'s type designator may name — itself and
    /// its `is_a` descendants — resolved once per class.
    fn family(&mut self, class_name: &str) -> &Vec<String> {
        if !self.family_by_class.contains_key(class_name) {
            let family: Vec<String> = self
                .schema
                .classes
                .keys()
                .filter(|name| {
                    crate::linkml_resolve::class_satisfies(self.schema, name, class_name)
                })
                .cloned()
                .collect();
            self.family_by_class.insert(class_name.to_string(), family);
        }
        &self.family_by_class[class_name]
    }

    /// What an authored designator value names, members first: a
    /// member's own name or IRI wins outright. Otherwise — and only when
    /// every carrier of the key treats it as a designator, since a value
    /// on a key some member reads as plain data could simply be that
    /// member's content — the owners' `is_a` families answer through
    /// [`Self::member_by_family`].
    fn designator_names<'c>(
        &mut self,
        candidates: &[&'c String],
        owners: &[&'c String],
        ordinary_carrier: bool,
        named: &str,
    ) -> crate::linkml_resolve::ClassMatch<'c> {
        match crate::linkml_resolve::class_named_by(self.schema, candidates, named) {
            crate::linkml_resolve::ClassMatch::None if !ordinary_carrier => {
                self.member_by_family(owners, named)
            }
            direct => direct,
        }
    }

    /// The one designator-owning member whose `is_a` family contains the
    /// class the authored value names — how a designator picks a member
    /// by naming its subclass. Consulting only the key's owners is what
    /// guarantees the chosen member's own designator re-resolves the
    /// same value at build time, so the record builds as the named
    /// subclass. A value reaching into several owners' families names no
    /// single member; the caller reports it, never guesses. (This is the
    /// unique-winner-else-ambiguous rule again — see
    /// [`unique_best_scored`] — over family membership.)
    fn member_by_family<'c>(
        &mut self,
        owners: &[&'c String],
        named: &str,
    ) -> crate::linkml_resolve::ClassMatch<'c> {
        let schema = self.schema;
        // A bare class name answers with one chain walk per owner; the
        // family materializes only for the IRI/CURIE spellings.
        if schema.classes.contains_key(named) {
            let mut hits = owners
                .iter()
                .filter(|m| crate::linkml_resolve::class_satisfies(schema, named, m));
            return match (hits.next(), hits.next()) {
                (Some(one), None) => crate::linkml_resolve::ClassMatch::One(one.as_str()),
                (Some(_), Some(_)) => crate::linkml_resolve::ClassMatch::Several,
                (None, _) => crate::linkml_resolve::ClassMatch::None,
            };
        }
        let mut winner: Option<&'c str> = None;
        for member in owners {
            let family: Vec<&String> = self.family(member).iter().collect();
            // Within one family even an ambiguous hit determines the
            // member — which subclass is blurred, and the builder
            // degrades that to the plain member, as a single-class range
            // would.
            if !matches!(
                crate::linkml_resolve::class_named_by(schema, &family, named),
                crate::linkml_resolve::ClassMatch::None
            ) {
                if winner.is_some() {
                    return crate::linkml_resolve::ClassMatch::Several;
                }
                winner = Some(member.as_str());
            }
        }
        winner.map_or(
            crate::linkml_resolve::ClassMatch::None,
            crate::linkml_resolve::ClassMatch::One,
        )
    }

    /// Whether any candidate class carries `key` as an effective slot —
    /// the one fact behind both halves of the list-vs-dict question:
    /// [`Self::reads_as_wrapped_dict`] and the field-named-key guard in
    /// [`Self::collect_dict_entries`].
    fn any_candidate_carries(&mut self, candidates: &[&String], key: &str) -> bool {
        candidates.iter().any(|c| self.class_carries(c, key))
    }

    /// Whether a mapping reads as an identifier-keyed dict of records
    /// rather than one record: a class to be a record of (at a scalar
    /// range a mapping is a value outside it, whatever its entries), at
    /// least two entries (a single unknown
    /// field is far likelier a typo'd or extension field on a record,
    /// which builds and is reported by name), at least one value itself
    /// a mapping, no sequence values, and no string key naming an
    /// effective slot of any candidate — an unquoted number or boolean
    /// key names no slot either. Building such a mapping as a record
    /// would mint one phantom named after nothing the data authored.
    fn reads_as_wrapped_dict(
        &mut self,
        candidates: &[&String],
        map: &serde_norway::Mapping,
    ) -> bool {
        !candidates.is_empty()
            && map.len() >= 2
            && map
                .iter()
                .any(|(_, value)| matches!(value, serde_norway::Value::Mapping(_)))
            && map.iter().all(|(key, value)| {
                !matches!(value, serde_norway::Value::Sequence(_))
                    && key
                        .as_str()
                        .is_none_or(|k| !self.any_candidate_carries(candidates, k))
            })
    }

    /// Record a collection entry that loaded nothing, and why, naming the
    /// record being built when the entry sits below one.
    fn note_unusable(&mut self, slot: &str, key: Option<String>, reason: String) {
        self.unusable_entries.push(UnusableCollectionEntry {
            record: self.current_holder.clone(),
            slot: slot.to_string(),
            key,
            reason,
        });
    }

    /// Whether LinkML reads this slot's class-ranged values as references
    /// only: no class in its range is inlined under the model's one rule
    /// ([`is_inlined`](crate::linkml_resolve::is_inlined)). A union mixing
    /// referenced and inlined members is left alone rather than judged by
    /// one of them.
    fn declares_references_only(
        &mut self,
        slot: &crate::linkml::SlotDefinition,
        class_targets: &[&String],
    ) -> bool {
        !class_targets.is_empty()
            && class_targets.iter().all(|class| {
                let resolved = self.resolved_slots(class);
                !crate::linkml_resolve::is_inlined(
                    slot,
                    resolved.iter().map(|(n, rs)| (n, &rs.definition)),
                )
            })
    }

    /// Count `count` records authored inline at `slot` on `holder` (the
    /// record being built, or the container's own id between records),
    /// when the slot declares references; a slot that inlines by
    /// declaration or by its range records nothing.
    fn note_inline_records(
        &mut self,
        holder: Option<String>,
        slot_def: &crate::linkml::SlotDefinition,
        slot: &str,
        class_targets: &[&String],
        count: usize,
    ) {
        if count == 0 || !self.declares_references_only(slot_def, class_targets) {
            return;
        }
        self.undeclared_inlinings
            .entry((holder.clone(), slot.to_string()))
            .and_modify(|u| u.count += count)
            .or_insert_with(|| UndeclaredInlining {
                record: holder,
                slot: slot.to_string(),
                ranges: class_targets.iter().map(|r| (*r).clone()).collect(),
                count,
                multivalued: crate::linkml_resolve::effective_cardinality(slot_def).multivalued,
                inlined: slot_def.inlined,
            });
    }

    /// The union member the authored keys name. Candidates arrive
    /// deduplicated. LinkML's type designator decides first: every
    /// designator key any member declares is consulted; a string value
    /// naming a member (by name, IRI, or CURIE) wins, and two designators
    /// naming different members — or an unusable value on a key every
    /// carrier marks as a designator — leave the entry ambiguous, never
    /// guessed. A key that is an ordinary slot for some member may be
    /// plain data, so an unresolved value there falls to the heuristic:
    /// the member matching the most keys wins, ties stay ambiguous.
    fn disambiguate_class(
        &mut self,
        candidates: &[&String],
        map: &serde_norway::Mapping,
    ) -> ClassChoice {
        // The dict-of-records shape is checked before any class can be
        // chosen — the single-candidate shortcut below would otherwise
        // commit to a record no key of the data describes.
        if self.reads_as_wrapped_dict(candidates, map) {
            return ClassChoice::WrappedDict;
        }
        if let [one] = candidates {
            return ClassChoice::One((*one).clone());
        }
        let mut designator_keys: Vec<String> = Vec::new();
        for candidate in candidates {
            if let Some(key) = self.designator_slot(candidate)
                && !designator_keys.contains(&key)
            {
                designator_keys.push(key);
            }
        }
        let mut chosen: Option<&str> = None;
        for key in &designator_keys {
            let Some(value) = map.get(key.as_str()) else {
                continue;
            };
            // Who reads this key: the members whose own designator it is,
            // and whether any member reads it as plain data instead.
            let owners: Vec<&String> = candidates
                .iter()
                .filter(|c| self.designator_slot(c).as_deref() == Some(key))
                .copied()
                .collect();
            let ordinary_carrier = candidates.iter().any(|c| {
                self.designator_slot(c).as_deref() != Some(key) && self.class_carries(c, key)
            });
            let resolved = value
                .as_str()
                .map(|named| self.designator_names(candidates, &owners, ordinary_carrier, named));
            match resolved {
                Some(crate::linkml_resolve::ClassMatch::One(name)) => {
                    if chosen.is_some_and(|already| already != name) {
                        return ClassChoice::Ambiguous;
                    }
                    chosen = Some(name);
                }
                Some(crate::linkml_resolve::ClassMatch::Several) => return ClassChoice::Ambiguous,
                Some(crate::linkml_resolve::ClassMatch::None) | None => {
                    // Every carrier treats the key as a designator, so an
                    // unanswerable value is explicit-but-unanswerable —
                    // a report, never a guess.
                    if !ordinary_carrier {
                        return ClassChoice::Ambiguous;
                    }
                }
            }
        }
        if let Some(name) = chosen {
            return ClassChoice::One(name.to_string());
        }
        let keys: Vec<&str> = map.keys().filter_map(|k| k.as_str()).collect();
        let scored: Vec<(usize, &str)> = candidates
            .iter()
            .map(|name| (self.key_match_count(name, &keys), name.as_str()))
            .collect();
        match unique_best_scored(&scored) {
            Some(name) => ClassChoice::One((*name).to_string()),
            None => ClassChoice::Ambiguous,
        }
    }

    /// Read the single-valued union of classes on a container that is no
    /// record: a mapping naming one member is built, a scalar cites a
    /// record where [`citation`](Self::citation) says it does, and any
    /// other scalar is the wrong kind, as at a single class, or an unusable
    /// entry where the slot declares inlining (a list or a null is read
    /// with the container's own fields).
    fn collect_union_records(
        &mut self,
        slot: &str,
        slot_def: &crate::linkml::SlotDefinition,
        candidates: &[&String],
        value: &serde_norway::Value,
    ) -> Vec<Contained> {
        if let Some((id, written)) = self.citation(value, slot_def, candidates) {
            return vec![Contained::Record {
                id,
                held: false,
                written,
            }];
        }
        match value {
            serde_norway::Value::Mapping(map) => {
                let reason = match self.disambiguate_class(candidates, map) {
                    ClassChoice::One(class) => {
                        return match self.build_record(&class, None, value) {
                            Some(built) => {
                                self.note_top_level_id(built.0.clone());
                                self.note_inline_records(None, slot_def, slot, candidates, 1);
                                vec![Contained::object(built)]
                            }
                            None => Vec::new(),
                        };
                    }
                    ClassChoice::Ambiguous => UNION_AMBIGUITY_REASON,
                    ClassChoice::WrappedDict => WRAPPED_DICT_REASON,
                };
                self.note_unusable(slot, None, reason.to_string());
                Vec::new()
            }
            other if crate::linkml_resolve::declares_inlining(slot_def) => {
                self.note_unusable(slot, None, inline_only_reason(other));
                Vec::new()
            }
            // LinkML refuses a scalar citing no member's record
            // (`conformance/probe_vessel_fields.py`).
            other => vec![Contained::Unexpected(yaml_shape(other))],
        }
    }

    /// The records of a class-ranged container collection — one class or
    /// a union, list and identifier-keyed dict spellings alike; the
    /// spelling of a collection must not decide whether its data
    /// survives. Each entry chooses its class on its own: a mapping by
    /// the member its keys name, a compact SimpleDict scalar by the one
    /// member with a single open slot to fill. An entry naming no single
    /// member is recorded as unusable, never built by guessing and never
    /// dropped silently. Returns the contained ids, held by role.
    fn collect_collection(
        &mut self,
        slot: &str,
        slot_def: &crate::linkml::SlotDefinition,
        holder: &Option<String>,
        candidates: &[&String],
        value: &serde_norway::Value,
    ) -> Vec<Contained> {
        let mut ids = Vec::new();
        match value {
            serde_norway::Value::Sequence(items) => {
                for (index, item) in items.iter().enumerate() {
                    self.at_entry(index, |loader| {
                        loader.collect_entry(slot, slot_def, holder, candidates, item, &mut ids);
                    });
                }
            }
            serde_norway::Value::Mapping(map) => {
                // Container entries join top-level duplicate accounting and
                // are held by role; a record's own dict collection follows
                // record-level restatement rules instead.
                let entries = self.collect_dict_entries(slot, candidates, map);
                self.note_inline_records(holder.clone(), slot_def, slot, candidates, entries.len());
                for (id, _) in entries {
                    self.note_top_level_id(id.clone());
                    ids.push(Contained::object((id, true)));
                }
            }
            // The container reads a null, and one value where the list
            // belongs, with its own fields, so only a tagged value reaches
            // this.
            other => self.note_unusable(
                slot,
                None,
                format!(
                    "is {}, not a list or an identifier-keyed dict; write the collection as a \
                     list, even of one entry",
                    yaml_shape(other)
                ),
            ),
        }
        ids
    }

    /// One entry of a container collection's list, its outcome pushed
    /// onto `ids`.
    fn collect_entry(
        &mut self,
        slot: &str,
        slot_def: &crate::linkml::SlotDefinition,
        holder: &Option<String>,
        candidates: &[&String],
        item: &serde_norway::Value,
        ids: &mut Vec<Contained>,
    ) {
        // A scalar citing a record is LinkML's non-inlined form, held by
        // role like an inline entry. Whether it resolves is the integrity
        // pass's question.
        if let Some((id, written)) = self.citation(item, slot_def, candidates) {
            ids.push(Contained::Record {
                id,
                held: true,
                written,
            });
            return;
        }
        match item {
            // LinkML refuses a list inside the collection's list
            // (`conformance/probe_value_arity.py`).
            serde_norway::Value::Sequence(_) => {
                self.note_unusable(slot, None, NESTED_LIST_REASON.to_string())
            }
            serde_norway::Value::Mapping(map) => match self.disambiguate_class(candidates, map) {
                ClassChoice::One(class) => {
                    if let Some((id, _)) = self.build_record(&class, None, item) {
                        self.note_top_level_id(id.clone());
                        ids.push(Contained::object((id, true)));
                        self.note_inline_records(holder.clone(), slot_def, slot, candidates, 1);
                    }
                }
                ClassChoice::Ambiguous => {
                    self.note_unusable(slot, None, UNION_AMBIGUITY_REASON.to_string())
                }
                ClassChoice::WrappedDict => {
                    self.note_unusable(slot, None, WRAPPED_DICT_REASON.to_string())
                }
            },
            serde_norway::Value::Null => {
                self.note_unusable(slot, None, NULL_ENTRY_REASON.to_string())
            }
            // A scalar citing no record is the wrong kind where the slot
            // holds references, as at a record's slot; where it holds its
            // records inline, no scalar is an entry.
            other if self.declares_references_only(slot_def, candidates) => {
                ids.push(Contained::Unexpected(yaml_shape(other)))
            }
            other => self.note_unusable(slot, None, inline_only_reason(other)),
        }
    }

    /// Build the records of a collection authored in a dict spelling — an
    /// identifier-keyed mapping of records, or the compact SimpleDict form.
    /// Returns each built record's id and whether this call materialized
    /// it; entries that build nothing land in the unusable channel.
    fn collect_dict_entries(
        &mut self,
        slot: &str,
        candidates: &[&String],
        map: &serde_norway::Mapping,
    ) -> Vec<(String, bool)> {
        let mut ids = Vec::new();
        let empty = serde_norway::Value::Mapping(serde_norway::Mapping::new());
        let mut spelled = std::collections::HashSet::new();
        for (index, (key, record)) in map.iter().enumerate() {
            // See `key_spelling` for which keys name a record.
            let key_spelling = key_spelling(key);
            let key_str = key_spelling.as_deref();
            // `42` and `'42'` are two YAML keys spelling one.
            if let Some(k) = key_str
                && !spelled.insert(k.to_string())
            {
                self.note_unusable(
                    slot,
                    Some(k.to_string()),
                    "repeats a key of this dict; each entry's key is its own record's id"
                        .to_string(),
                );
                continue;
            }
            // LinkML reads an entry with a null body as a record carrying
            // only its key (`conformance/probe_null_values.py`).
            let record = if record.is_null() && key_str.is_some() {
                &empty
            } else {
                record
            };
            // A key that is a member's own slot name is almost
            // certainly an un-wrapped inline record, not an id —
            // building it would mint a phantom named after a field.
            if let Some(k) = key_str
                && self.any_candidate_carries(candidates, k)
            {
                self.note_unusable(slot, Some(k.to_string()), field_named_key_reason(k));
                continue;
            }
            match record {
                serde_norway::Value::Mapping(entry) => {
                    if key_str.is_none() {
                        self.note_unusable(
                            slot,
                            None,
                            format!("{}; the record loads by its own id", key_refusal(key)),
                        );
                    }
                    match self.disambiguate_class(candidates, entry) {
                        ClassChoice::One(class) => {
                            if let Some(k) = key_str
                                && !self.entry_key_fits(slot, &class, k, entry)
                            {
                                continue;
                            }
                            let built = self.at_entry(index, |loader| {
                                loader.build_record(&class, key_str, record)
                            });
                            ids.extend(built);
                        }
                        ClassChoice::Ambiguous => self.note_unusable(
                            slot,
                            key_str.map(str::to_string),
                            UNION_AMBIGUITY_REASON.to_string(),
                        ),
                        ClassChoice::WrappedDict => self.note_unusable(
                            slot,
                            key_str.map(str::to_string),
                            WRAPPED_DICT_REASON.to_string(),
                        ),
                    }
                }
                _ => {
                    let Some(k) = key_str else {
                        self.note_unusable(slot, None, key_refusal(key));
                        continue;
                    };
                    let built = self.at_entry(index, |loader| {
                        loader.build_simple_dict_entry(slot, candidates, k, record)
                    });
                    ids.extend(built);
                }
            }
        }
        ids
    }

    /// Whether a dict entry keyed `key` can be built as a record of
    /// `class`, reporting a key that does not fit. LinkML keys a dict of
    /// records by their identifier, so a key on a class with none is in no
    /// slot and reaches no output, though the record still builds. LinkML
    /// refuses a body naming another record than its key does
    /// (`conformance/probe_dict_keys.py`), so that entry builds nothing.
    fn entry_key_fits(
        &mut self,
        slot: &str,
        class: &str,
        key: &str,
        entry: &serde_norway::Mapping,
    ) -> bool {
        let Some((id_name, _)) = self.id_slot(class) else {
            self.note_unusable(slot, Some(key.to_string()), keyless_reason(class));
            return true;
        };
        // Both read as the identifier's range reads them, so `'1.0'` and
        // `1.0` name one record.
        let resolved = self.resolved_slots(class);
        let named = scalar_to_display(&key_value(self.schema, id_range(&resolved, &id_name), key));
        let Some(own) = own_id(entry, &id_name).filter(|own| *own != named) else {
            return true;
        };
        self.note_unusable(
            slot,
            Some(key.to_string()),
            format!(
                "names itself `{own}`; a dict entry's key is its identifier, so the two must agree"
            ),
        );
        false
    }

    /// A compact SimpleDict entry builds as the one union member with a
    /// single open slot for the scalar; zero or several members leave no
    /// fact about which slot it fills, so the entry is unusable. Returns
    /// the built record's id and whether this call materialized it.
    fn build_simple_dict_entry(
        &mut self,
        slot: &str,
        candidates: &[&String],
        key: &str,
        record: &serde_norway::Value,
    ) -> Option<(String, bool)> {
        let mut winner: Option<&String> = None;
        for candidate in candidates {
            if self.simple_dict_slot(candidate).is_some() {
                if winner.is_some() {
                    self.note_unusable(
                        slot,
                        Some(key.to_string()),
                        "could fill a slot of more than one union member — spell the \
                         record out with its fields"
                            .to_string(),
                    );
                    return None;
                }
                winner = Some(candidate);
            }
        }
        let Some(class) = winner else {
            self.note_unusable(
                slot,
                Some(key.to_string()),
                "is a compact entry, but no class of the range has a single open slot to fill"
                    .to_string(),
            );
            return None;
        };
        let primary = self
            .simple_dict_slot(class)
            .expect("winner admitted a primary slot");
        let mut widened = serde_norway::Mapping::new();
        widened.insert(serde_norway::Value::String(primary), record.clone());
        self.build_record(class, Some(key), &serde_norway::Value::Mapping(widened))
    }

    /// Record `id` as claimed by more than one record, listed once.
    fn note_duplicate_id(&mut self, id: String) {
        if !self.duplicate_ids.contains(&id) {
            self.duplicate_ids.push(id);
        }
    }

    /// Record a top-level record's id; a second use of an id already claimed by
    /// a top-level record is a duplicate identifier (listed once).
    fn note_top_level_id(&mut self, id: String) {
        if !self.top_level_seen.insert(id.clone()) {
            self.note_duplicate_id(id);
        }
    }

    /// One record at a single-valued class-ranged container slot: an inline
    /// mapping materializes that record (containment), a scalar cites one
    /// where [`citation`](Self::citation) says it does, and any other
    /// scalar is the wrong kind, or an unusable entry where the slot
    /// declares inlining. The container reads a list here, or a null, with
    /// its own fields, so neither reaches this.
    fn collect_single(
        &mut self,
        slot: &str,
        slot_def: &crate::linkml::SlotDefinition,
        holder: &Option<String>,
        class_name: &str,
        value: &serde_norway::Value,
    ) -> Vec<Contained> {
        let class_string = class_name.to_string();
        if let Some((id, written)) = self.citation(value, slot_def, &[&class_string]) {
            return vec![Contained::Record {
                id,
                held: false,
                written,
            }];
        }
        match value {
            serde_norway::Value::Mapping(map) => {
                // The class is fixed, but the shape still chooses: a
                // mapping reading as an id-keyed dict is refused here
                // exactly as a collection entry would be.
                match self.disambiguate_class(&[&class_string], map) {
                    ClassChoice::One(class) => self
                        .build_record(&class, None, value)
                        .map(|built| {
                            self.note_top_level_id(built.0.clone());
                            self.note_inline_records(
                                holder.clone(),
                                slot_def,
                                slot,
                                &[&class_string],
                                1,
                            );
                            vec![Contained::object(built)]
                        })
                        .unwrap_or_default(),
                    ClassChoice::Ambiguous => Vec::new(),
                    ClassChoice::WrappedDict => {
                        self.note_unusable(slot, None, WRAPPED_DICT_REASON.to_string());
                        Vec::new()
                    }
                }
            }
            other if crate::linkml_resolve::declares_inlining(slot_def) => {
                self.note_unusable(slot, None, inline_only_reason(other));
                Vec::new()
            }
            // A scalar citing no record is the wrong kind, as LinkML reads
            // it (`conformance/probe_vessel_fields.py`).
            other => vec![Contained::Unexpected(yaml_shape(other))],
        }
    }

    /// Materialize one record of `class_name` and return its id (so an inlined
    /// object can be referenced by its container) plus whether this call
    /// materialized it — `false` when the id was already taken, so the caller
    /// is restating an existing record rather than holding a new one, and
    /// when the record is a copy of one it sits inside, which the caller
    /// cites and which is checked once that record has been read.
    /// `dict_key`, when present, is the record's identifier from an
    /// identifier-keyed collection. A record with no authored identifier
    /// is named by `self.place`, which the caller set to where it sits.
    fn build_record(
        &mut self,
        class_name: &str,
        dict_key: Option<&str>,
        record: &serde_norway::Value,
    ) -> Option<(String, bool)> {
        let read = self.read_record(class_name, dict_key, record, false)?;
        let id = read.id.clone();
        if !read.anonymous
            && self.expand_scope.iter().any(|frame| {
                frame.record == id
                    && frame
                        .copyable
                        .as_deref()
                        .is_some_and(|class| read.types == [class])
            })
        {
            // A copy of a record this one sits inside, of its class and
            // under its identifier, is that record, cited
            // (`conformance/probe_inlined_self.py`); what it restates is
            // checked against that record once it has been read, and the
            // copy itself is checked where it sits, as LinkML checks it.
            self.self_copies.push((self.place.clone(), read));
            return Some((id, false));
        }
        let copies: Vec<(String, Instance)>;
        (copies, self.self_copies) = std::mem::take(&mut self.self_copies)
            .into_iter()
            .partition(|(_, copy)| copy.id == id);
        if read.anonymous {
            self.anonymous_ids.insert(id.clone());
        }
        let materialized = self.seen.insert(id.clone());
        if materialized {
            self.instances.push(read);
        } else if let Some(existing) = self.instances.iter().find(|i| i.id == id)
            && loses_content(existing, &read)
        {
            self.note_duplicate_id(id.clone());
        }
        if !copies.is_empty() {
            self.absorb_copies(&id, copies);
        }
        Some((id, materialized))
    }

    /// Check each copy of record `id` found inside it against the record
    /// kept under that id, carry over the records each copy held, and keep
    /// the copy, named by where it sits, for validation.
    fn absorb_copies(&mut self, id: &str, copies: Vec<(String, Instance)>) {
        let Some(kept) = self.instances.iter_mut().find(|i| i.id == id) else {
            return;
        };
        let lost = copies.iter().any(|(_, copy)| loses_content(kept, copy));
        // A record first built inside a copy is held by the record the copy
        // stands for, whichever of the two mentions came first.
        let held_by_copies: Vec<(&str, &str)> = copies
            .iter()
            .flat_map(|(_, copy)| &copy.slot_values)
            .flat_map(|sv| {
                sv.values.iter().filter_map(move |v| match v {
                    InstanceValue::Reference {
                        target, held: true, ..
                    } => Some((sv.slot.as_str(), target.as_str())),
                    _ => None,
                })
            })
            .collect();
        for sv in &mut kept.slot_values {
            let slot = sv.slot.as_str();
            for value in &mut sv.values {
                if let InstanceValue::Reference { target, held, .. } = value
                    && held_by_copies.contains(&(slot, target.as_str()))
                {
                    *held = true;
                }
            }
        }
        if lost {
            self.note_duplicate_id(id.to_string());
        }
        for (place, mut copy) in copies {
            copy.id = place;
            copy.anonymous = true;
            self.checked_copies.push(copy);
        }
    }

    /// One record of `class_name`, read but not yet materialized: its
    /// nested records are built, and the findings about its fields noted.
    /// `vessel` reads the dataset container that is no record: it is
    /// named `(root)` whatever key it authors, and what sits in its
    /// fields is named as under any container slot, with no holder.
    fn read_record(
        &mut self,
        class_name: &str,
        dict_key: Option<&str>,
        record: &serde_norway::Value,
        vessel: bool,
    ) -> Option<Instance> {
        self.schema.classes.get(class_name)?;
        let map = record.as_mapping()?;
        // LinkML's single-class designator use: the record instantiates
        // the subclass its authored type designator names, not the
        // declared range.
        let designated = self.designated_subclass(class_name, map);
        let class_name = designated.as_deref().unwrap_or(class_name);
        // The provenance-resolved view: each slot's induced range is
        // available there — an `any_of` union has several range targets
        // and no scalar `range:`, so reading `range` alone would see
        // nothing, silently turning references into literals.
        let resolved = self.resolved_slots(class_name);

        // A record is identified by its `identifier` slot or, failing that,
        // its `key` slot — LinkML's globally- and container-unique forms.
        let (id_slot, by_identifier) = self.id_slot(class_name).unzip();
        // A name/label/title slot supplies the display label, LinkML-conventionally.
        let label_slot = resolved
            .keys()
            .find(|n| matches!(n.as_str(), "name" | "label" | "title"))
            .cloned();

        let string_field = |name: Option<&str>| {
            name.and_then(|n| map.get(n))
                .and_then(serde_norway::Value::as_str)
                .map(str::to_string)
        };

        // Only the class's identifier or key names a record. One whose
        // class declares neither, or that omits the value, has no identity
        // (LinkML's RDF makes it a blank node,
        // `conformance/probe_anonymous_records.py`), and its handle is where
        // it sits: a label is not an identifier, and a count of the records
        // read so far is the same in every dataset.
        let place = std::mem::take(&mut self.place);
        // A dict key is read as the identifier's range reads it, and names
        // the record by that reading, so `'042'` and `42` are one record
        // under an integer identifier.
        let key_as_id = dict_key
            .zip(id_slot.as_deref())
            .map(|(key, id_name)| key_value(self.schema, id_range(&resolved, id_name), key));
        let authored_id = id_slot.as_deref().and_then(|id_name| {
            key_as_id
                .as_ref()
                .map(scalar_to_display)
                .or_else(|| own_id(map, id_name))
        });
        let authored_id = authored_id.filter(|_| !vessel);
        let anonymous = authored_id.is_none();
        let id = match authored_id {
            Some(id) => id,
            None if vessel => DATASET.to_string(),
            None => place.clone(),
        };
        let label = string_field(label_slot.as_deref()).unwrap_or_else(|| {
            if anonymous {
                id.clone()
            } else {
                capitalize_first(&id)
            }
        });

        let mut literals: Vec<(String, String)> = Vec::new();
        let mut references: Vec<Reference> = Vec::new();
        let mut slot_values: Vec<SlotValue> = Vec::new();
        let holder = (!vessel).then(|| id.clone());
        let previous_holder = std::mem::replace(&mut self.current_holder, holder);
        let mut frame = self.expand_frame(&id, map, &resolved, dict_key, id_slot.as_deref());
        if !anonymous && by_identifier == Some(true) {
            frame.copyable = Some(class_name.to_string());
        }
        self.expand_scope.push(frame);
        let types_of_record = [class_name.to_string()];
        for (field_key, field_value) in map {
            let Some(field) = field_key.as_str() else {
                self.note_non_string_key(id.clone(), class_name, field_key);
                continue;
            };
            let slot = resolved.get(field).map(|rs| &rs.definition);
            if slot.is_none() {
                self.undeclared_fields.push(UndeclaredField {
                    record: id.clone(),
                    class: class_name.to_string(),
                    field: field.to_string(),
                    key_kind: None,
                });
            }
            // LinkML reads a slot set to null as absent, whatever its range,
            // except a type designator, which must name a class
            // (`conformance/probe_null_values.py`).
            if field_value.is_null() && !slot.is_some_and(|s| s.designates_type) {
                continue;
            }
            // The slot's range targets: the ranges its values are read
            // under, else the declared scalar range.
            let ranges: Vec<String> = resolved
                .get(field)
                .map(|rs| rs.effective_ranges().to_vec())
                .unwrap_or_default();
            let property = slot
                .map(|s| s.annotations.label_or(field))
                .unwrap_or_else(|| field.to_string());
            // The identifier, label, and description slots are recorded in the
            // typed `slot_values` (the validation view needs their presence) but
            // not repeated in the display `literals`/`references`, since the id,
            // label, and description surface as their own fields.
            let display = Some(field) != id_slot.as_deref()
                && Some(field) != label_slot.as_deref()
                && field != "description";
            // A slot with an `expand_against` declaration reads its bare
            // values against the base slot's value on this record. The
            // base is resolved here; whether a gap exists is decided at
            // the value, where bareness is known. An undeclared field is
            // never expanded — the declaration binds the class's slot,
            // not a stray same-named key.
            let governed_base: Option<String> = slot
                .and(self.expansions.governing(&types_of_record, field))
                .cloned();
            let mut container_base: Option<String> = None;
            let mut supplier: Option<String> = None;
            let expand = governed_base.as_deref().map(|base_slot| {
                let (supplied_by, resolved) =
                    match base_from_mapping(map, base_slot, dict_key, id_slot.as_deref()) {
                        OwnBase::Value(base) => (None, Ok(base)),
                        OwnBase::Unusable(reason) => (None, Err(NoBase::Unusable(reason))),
                        // The record supplies nothing itself: the nearest
                        // containing record that carries the base speaks
                        // for it — a benchmark states its target once,
                        // above its questions — and a finding names it
                        // when what it said was unusable.
                        OwnBase::Absent => match self.containing_base(base_slot) {
                            Some((who, candidate)) => (
                                Some(supplier.insert(who).as_str()),
                                match candidate {
                                    Ok(value) => Ok(container_base.insert(value).as_str()),
                                    Err(reason) => Err(NoBase::Unusable(reason)),
                                },
                            ),
                            None => (None, Err(NoBase::Absent)),
                        },
                    };
                ExpandBase {
                    base_slot,
                    supplied_by,
                    resolved,
                }
            });
            self.place = place_in(self.current_holder.as_deref(), field);
            self.ingest_field(
                field,
                &ranges,
                slot.is_some_and(|s| crate::linkml_resolve::effective_cardinality(s).multivalued),
                &property,
                field_value,
                display,
                expand,
                slot,
                &mut literals,
                &mut references,
                &mut slot_values,
            );
        }
        self.expand_scope.pop();
        self.current_holder = previous_holder;
        self.place = place;
        // An identifier supplied as an identifier-keyed collection's map key is
        // an authored value too — record it so a validator sees it present.
        if let (Some(key), Some(id_name)) = (key_as_id, id_slot.as_deref())
            && !slot_values.iter().any(|sv| sv.slot == id_name)
        {
            slot_values.push(SlotValue {
                slot: id_name.to_string(),
                values: vec![InstanceValue::Scalar(key)],
            });
        }
        literals.sort();
        references.sort_by(|a, b| (&a.property, &a.target).cmp(&(&b.property, &b.target)));
        slot_values.sort_by(|a, b| a.slot.cmp(&b.slot));

        Some(Instance {
            id,
            iri: None,
            uri_unresolved: false,
            label,
            description: string_field(Some("description")),
            types: vec![class_name.to_string()],
            literals,
            references,
            slot_values,
            // Set once the dataset's root is known, not here.
            scope: None,
            anonymous,
        })
    }

    /// Route one slot value into the typed `slot_values` (always) and, when
    /// `display`, the display `literals`/`references`. A scalar becomes a
    /// literal; a class-ranged scalar an id reference, a class-ranged mapping a
    /// nested record plus a reference. Recurses over sequence elements.
    ///
    /// Record one authored field value, classified by the slot's range
    /// targets.
    ///
    /// A union of classes makes string values references, so the instance
    /// graph draws edges and the integrity pass can check the targets. A
    /// union mixing classes with types or enums keeps strings as scalars —
    /// a string could legitimately be either, and validate resolves the
    /// ambiguity per branch. An inlined object is built when its authored
    /// fields name one class target — one range class, or the union member
    /// matching the most authored keys; a mapping that fits several
    /// members equally, or none at all, is recorded as unusable rather
    /// than built by guessing.
    #[allow(clippy::too_many_arguments)]
    fn ingest_field(
        &mut self,
        slot: &str,
        ranges: &[String],
        multivalued: bool,
        property: &str,
        value: &serde_norway::Value,
        display: bool,
        expand: Option<ExpandBase>,
        slot_def: Option<&crate::linkml::SlotDefinition>,
        literals: &mut Vec<(String, String)>,
        references: &mut Vec<Reference>,
        slot_values: &mut Vec<SlotValue>,
    ) {
        // None of these loads; an undeclared field has no slot to hold
        // it to.
        if slot_def.is_some()
            && let Some(shape) = misshapen(value, multivalued, || {
                let (class_targets, all_classes) = class_targets_of(self.schema, ranges);
                is_record_collection(multivalued, &class_targets, all_classes)
            })
        {
            push_slot_value(slot_values, slot, InstanceValue::Unexpected(shape));
            return;
        }
        if let serde_norway::Value::Sequence(items) = value {
            // Each list element is one value of the slot; a mapping among
            // them is a single record, never another dict collection —
            // the element that only reads as one is refused where every
            // mapping chooses its class, in `disambiguate_class`.
            for (index, item) in items.iter().enumerate() {
                self.at_entry(index, |loader| {
                    loader.ingest_field(
                        slot,
                        ranges,
                        false,
                        property,
                        item,
                        display,
                        expand,
                        slot_def,
                        literals,
                        references,
                        slot_values,
                    );
                });
            }
            return;
        }

        // A slot set to null never reaches here unless it is a type
        // designator, so this null is a list element or a designator's
        // value, and dropping it would silently shorten the list.
        if value.is_null() {
            push_slot_value(
                slot_values,
                slot,
                InstanceValue::Unexpected(yaml_shape(value)),
            );
            return;
        }

        let (class_targets, all_classes) = class_targets_of(self.schema, ranges);

        let reference_to = |target: String,
                            held: bool,
                            written: ValueShape,
                            external: bool,
                            references: &mut Vec<Reference>,
                            slot_values: &mut Vec<SlotValue>| {
            push_slot_value(
                slot_values,
                slot,
                InstanceValue::Reference {
                    target: target.clone(),
                    held,
                    written,
                },
            );
            if display {
                references.push(Reference {
                    property: property.to_string(),
                    target,
                    external,
                });
            }
        };

        match value {
            // A mapping at a multivalued class-ranged slot is a collection
            // in a dict spelling — identifier-keyed records or compact
            // SimpleDict entries — read as it would be on the container.
            // One deliberate divergence: restating an already-materialized
            // record here is a citation (`held: false`), matching this
            // record level's inline and list spellings, where a container
            // collection holds every entry by role.
            serde_norway::Value::Mapping(map)
                if is_record_collection(multivalued, &class_targets, all_classes) =>
            {
                let entries = self.collect_dict_entries(slot, &class_targets, map);
                if let Some(def) = slot_def {
                    let holder = self.current_holder.clone();
                    self.note_inline_records(holder, def, slot, &class_targets, entries.len());
                }
                // Each entry authored an inline record at a slot whose
                // declaration expects external references — a finding,
                // once per record, whatever the spelling.
                if let Some(expand_base) = expand
                    && !entries.is_empty()
                {
                    let record = self.holder_in_findings();
                    self.note_expansion_gap(
                        &record,
                        slot,
                        expand_base.base_slot,
                        ExpansionGapKind::InlineRecord,
                    );
                }
                // An unusable entry stays visible on the record, so a
                // count or an absence claim reads the slot as authored.
                for _ in 0..map.len().saturating_sub(entries.len()) {
                    push_slot_value(
                        slot_values,
                        slot,
                        InstanceValue::Unexpected(ValueShape::UnusableEntry),
                    );
                }
                for (target, materialized) in entries {
                    let external = self.leaves_dataset(&target);
                    reference_to(
                        target,
                        materialized,
                        ValueShape::Object,
                        external,
                        references,
                        slot_values,
                    );
                }
            }
            // An inlined mapping is its own record; recurse and edge to it.
            // At a union, the authored fields choose the class; when they
            // don't choose one member, the mapping is recorded as unusable
            // rather than built by guessing.
            serde_norway::Value::Mapping(map) => {
                match self.disambiguate_class(&class_targets, map) {
                    ClassChoice::One(class) => {
                        if let Some((target, materialized)) = self.build_record(&class, None, value)
                        {
                            if let Some(def) = slot_def {
                                let holder = self.current_holder.clone();
                                self.note_inline_records(holder, def, slot, &class_targets, 1);
                            }
                            if let Some(expand_base) = expand {
                                let record = self.holder_in_findings();
                                self.note_expansion_gap(
                                    &record,
                                    slot,
                                    expand_base.base_slot,
                                    ExpansionGapKind::InlineRecord,
                                );
                            }
                            let external = self.leaves_dataset(&target);
                            reference_to(
                                target,
                                materialized,
                                ValueShape::Object,
                                external,
                                references,
                                slot_values,
                            );
                        }
                    }
                    ClassChoice::Ambiguous => push_slot_value(
                        slot_values,
                        slot,
                        InstanceValue::Unexpected(yaml_shape(value)),
                    ),
                    ClassChoice::WrappedDict => {
                        self.note_unusable(slot, None, WRAPPED_DICT_REASON.to_string());
                        // A distinct kind: validate reports the unusable
                        // entry and leaves this value as slot presence, so
                        // one problem yields one report.
                        push_slot_value(
                            slot_values,
                            slot,
                            InstanceValue::Unexpected(ValueShape::UnusableEntry),
                        );
                    }
                }
            }
            // A scalar at an all-class range cites a record
            // ([`LinkmlLoader::citation`]) — unless the slot declares expansion,
            // in which case a bare scheme-less value is an anchor into the
            // declared base's namespace (the declaration only binds when no
            // local record of the range class can exist, so nothing is
            // shadowed). Any other scalar is an unusable entry where the
            // slot declares inlining (the declaration, not the range, as
            // `citation` reads a string), and otherwise recorded as the
            // mismatch it is, keeping the display references well-formed.
            other if all_classes => {
                match slot_def.and_then(|def| self.citation(other, def, &class_targets)) {
                    Some((text, written)) => {
                        let record = self.holder_in_findings();
                        let target = self
                            .expand_bare(expand, slot, &record, &text, true)
                            .unwrap_or(text);
                        let external = self.leaves_dataset(&target);
                        reference_to(target, false, written, external, references, slot_values);
                    }
                    None if slot_def.is_some_and(crate::linkml_resolve::declares_inlining) => {
                        self.note_unusable(slot, None, inline_only_reason(other));
                        push_slot_value(
                            slot_values,
                            slot,
                            InstanceValue::Unexpected(ValueShape::UnusableEntry),
                        );
                    }
                    None => push_slot_value(
                        slot_values,
                        slot,
                        InstanceValue::Unexpected(yaml_shape(other)),
                    ),
                }
            }
            // Scalar range, or a union mixing classes with types/enums: keep
            // the value as authored and let validation judge the branches.
            other => {
                if let Some(scalar) = scalar_value(other) {
                    let scalar = match scalar {
                        ScalarValue::String(bare) => {
                            let record = self.holder_in_findings();
                            match self.expand_bare(expand, slot, &record, &bare, false) {
                                Some(expanded) => ScalarValue::String(expanded),
                                None => ScalarValue::String(bare),
                            }
                        }
                        scalar => scalar,
                    };
                    if display {
                        literals.push((property.to_string(), scalar_to_display(&scalar)));
                    }
                    push_slot_value(slot_values, slot, InstanceValue::Scalar(scalar));
                } else {
                    push_slot_value(
                        slot_values,
                        slot,
                        InstanceValue::Unexpected(yaml_shape(other)),
                    );
                }
            }
        }
    }
}

/// A reference whose target lies outside this dataset.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct ExternalReference {
    pub referrer: String,
    pub property: String,
    pub target: String,
}

/// Whether a reference target names something outside this dataset: an
/// absolute IRI, or a CURIE against a prefix the schema declares.
///
/// A bare id — even one matching no record — is deliberately **not** external:
/// it is a promise about *this* dataset, and breaking that promise is the
/// dangling-reference error. An undeclared prefix is likewise no licence to
/// skip checks; it is far likelier a typo than an intended cross-graph link.
pub fn points_outside_dataset(schema: &SchemaDefinition, target: &str) -> bool {
    // `urn:` is an absolute scheme with no `://`, treated as absolute by
    // every other name resolution here (`expand_curie`, instance minting).
    if target.contains("://") || target.starts_with("urn:") {
        return true;
    }
    match target.split_once(':') {
        Some((prefix, _)) => schema.prefixes.contains_key(prefix),
        None => false,
    }
}

/// The shape of `value` when its list shape is one LinkML refuses at a
/// slot that is or is not `multivalued`, whatever a list's length
/// (`conformance/probe_value_arity.py`): a list where one value belongs
/// (a list inside a list among them), or one value where a list belongs.
/// A mapping at a slot that `holds_records` (asked only of a mapping at
/// a multivalued slot) is the dict spelling of a collection. A null
/// reaches a reader only as a type designator's value, which its own
/// check reports, and a tagged value is left to the readers.
fn misshapen(
    value: &serde_norway::Value,
    multivalued: bool,
    holds_records: impl FnOnce() -> bool,
) -> Option<ValueShape> {
    match value {
        serde_norway::Value::Sequence(_) => (!multivalued).then_some(ValueShape::List),
        serde_norway::Value::Mapping(_) => {
            (multivalued && !holds_records()).then_some(ValueShape::NotAList)
        }
        serde_norway::Value::Null | serde_norway::Value::Tagged(_) => None,
        _ => multivalued.then_some(ValueShape::NotAList),
    }
}

/// The string a dict key spells, as LinkML reads it: a string as itself,
/// an integer in decimal. `None` for any other key: LinkML's runtime spells
/// a float or a boolean as Python does (`True`), which no reader should
/// have to guess, and a null, a list, or an object spells no id.
fn key_spelling(key: &serde_norway::Value) -> Option<std::borrow::Cow<'_, str>> {
    match key {
        serde_norway::Value::String(text) => Some(std::borrow::Cow::Borrowed(text)),
        serde_norway::Value::Number(n) if !n.is_f64() => {
            Some(std::borrow::Cow::Owned(n.to_string()))
        }
        _ => None,
    }
}

/// Why a dict key that is no string or integer names no record, phrased
/// to follow "entry …": a number or a boolean can be quoted into an id,
/// and nothing else can.
fn key_refusal(key: &serde_norway::Value) -> String {
    match scalar_value(key) {
        Some(scalar) => format!(
            "has the key `{}`, which is not a string or an integer; quote it to make it an id",
            scalar_to_display(&scalar)
        ),
        None => format!("has {} as its key, which names no record", yaml_shape(key)),
    }
}

/// The one range a class's identifier is read under, when it has one.
fn id_range<'r>(
    resolved: &'r std::collections::BTreeMap<String, crate::linkml_resolve::ResolvedSlot>,
    id_name: &str,
) -> Option<&'r str> {
    match resolved.get(id_name)?.effective_ranges() {
        [one] => Some(one.as_str()),
        _ => None,
    }
}

/// How many entries a class-ranged value was written with: a list's
/// items, a dict's entries where the slot is a `collection`, and otherwise
/// the one value.
fn authored_entries(value: &serde_norway::Value, collection: bool) -> usize {
    match value {
        serde_norway::Value::Sequence(items) => items.len(),
        serde_norway::Value::Mapping(entries) if collection => entries.len(),
        _ => 1,
    }
}

/// A dict key read as its identifier's `range` reads it, as LinkML's
/// runtime reads it (`conformance/probe_dict_keys.py`): an integer range
/// takes `42` as the integer 42. A key its range cannot read stays text,
/// for validation to report as the wrong kind.
fn key_value(schema: &SchemaDefinition, range: Option<&str>, key: &str) -> ScalarValue {
    range
        .and_then(|r| crate::primitives::effective_primitive(schema, r))
        .and_then(|kind| crate::primitives::parse_lexical(kind, key))
        .unwrap_or_else(|| ScalarValue::String(key.to_string()))
}

/// The identifier a record's body names for itself at `id_name`, spelled as
/// a record's id is: a string as itself, any other scalar as it displays.
fn own_id(map: &serde_norway::Mapping, id_name: &str) -> Option<String> {
    map.get(id_name)
        .and_then(scalar_value)
        .map(|scalar| match scalar {
            ScalarValue::String(id) => id,
            other => scalar_to_display(&other),
        })
}

/// Why a scalar is no entry of a slot holding its records inline.
fn inline_only_reason(value: &serde_norway::Value) -> String {
    format!(
        "is {}; the slot holds its records inline, so an entry must be a record",
        yaml_shape(value)
    )
}

/// Whether a number has no fractional part, as an integer identifier's
/// value must not.
fn is_integral(number: &ScalarValue) -> bool {
    match number {
        ScalarValue::Integer(_) => true,
        ScalarValue::Float(f) => f.is_finite() && f.fract() == 0.0,
        _ => false,
    }
}

/// A YAML value's shape, for a value that does not fit where it was
/// authored: a number or boolean at a class-ranged slot, an object at a
/// scalar-ranged one, or a scalar where a collection belongs. (A slot set
/// to null is absent, so a null here is a list element, a designator's
/// value, or a mapping key.)
fn yaml_shape(value: &serde_norway::Value) -> ValueShape {
    match value {
        serde_norway::Value::Null => ValueShape::Null,
        serde_norway::Value::Bool(_) => ValueShape::Boolean,
        serde_norway::Value::Number(_) => ValueShape::Number,
        serde_norway::Value::Mapping(_) => ValueShape::Object,
        serde_norway::Value::String(_) => ValueShape::String,
        serde_norway::Value::Sequence(_) => ValueShape::List,
        serde_norway::Value::Tagged(_) => ValueShape::Other,
    }
}

/// Append `value` to the `slot`'s entry in `slot_values`, grouping a
/// multivalued slot's elements under one [`SlotValue`].
fn push_slot_value(slot_values: &mut Vec<SlotValue>, slot: &str, value: InstanceValue) {
    if let Some(sv) = slot_values.iter_mut().find(|sv| sv.slot == slot) {
        sv.values.push(value);
    } else {
        slot_values.push(SlotValue {
            slot: slot.to_string(),
            values: vec![value],
        });
    }
}

/// A format-neutral typed scalar from a YAML value; non-scalars yield `None`.
fn scalar_value(value: &serde_norway::Value) -> Option<ScalarValue> {
    match value {
        serde_norway::Value::String(s) => Some(ScalarValue::String(s.clone())),
        serde_norway::Value::Bool(b) => Some(ScalarValue::Boolean(*b)),
        serde_norway::Value::Number(n) => n
            .as_i64()
            .map(ScalarValue::Integer)
            .or_else(|| n.as_f64().map(ScalarValue::Float)),
        _ => None,
    }
}

/// A value's display form for messages — the scalar's display or a
/// reference's target id. Display only: two values whose displays collide
/// are not thereby the same value.
pub fn value_display(value: &InstanceValue) -> String {
    match value {
        InstanceValue::Scalar(s) => scalar_to_display(s),
        InstanceValue::Reference { target, .. } => target.clone(),
        InstanceValue::Unexpected(kind) => kind.to_string(),
    }
}

/// Render a typed scalar as its display string.
pub fn scalar_to_display(value: &ScalarValue) -> String {
    match value {
        ScalarValue::String(s) => s.clone(),
        ScalarValue::Integer(i) => i.to_string(),
        ScalarValue::Float(f) => f.to_string(),
        ScalarValue::Boolean(b) => b.to_string(),
    }
}

/// Local name of an IRI: the part after the last `#` or `/`, else the whole
/// string. Resolves a type IRI to a class id.
fn local_name(iri: &str) -> &str {
    iri.rsplit(['#', '/']).next().unwrap_or(iri)
}

/// Capitalize the first character, leaving the rest untouched — the
/// display label fallback when an individual has no `rdfs:label`, and each
/// word of a CamelCased element name.
pub(crate) fn capitalize_first(id: &str) -> String {
    let mut chars = id.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Record identity: the IRI a record mints, shared by the RDF A-box, the
// graph exports, the docs, and the cross-graph checks.
// ---------------------------------------------------------------------------

/// Absolute IRI for an instance — THE shared minting, so the RDF A-box, the
/// graph exports, and the docs agree on which individual is which. An
/// instance that already carries a resolved IRI (the OWL-sourced path) keeps
/// it; otherwise the id mints against the schema's prefixes (default prefix
/// for a bare id, any declared prefix for a CURIE id), falling back to
/// `{ontology}#{id}` when no prefix resolves. `None` for an
/// [`anonymous`](Instance::anonymous) record: its id is a place in one
/// dataset, and an IRI minted from it would name a different record in the
/// next.
pub fn instance_iri_string(schema: &SchemaDefinition, inst: &Instance) -> Option<String> {
    if inst.anonymous {
        return None;
    }
    if let Some(iri) = &inst.iri
        && !inst.uri_unresolved
    {
        return Some(iri.clone());
    }
    // A record named by CURIE or absolute IRI carries its own namespace — a
    // shared-vocabulary record, or one belonging to another graph — so its
    // dataset's scope does not apply to it. That asymmetry is what lets a
    // scoped dataset and a shared one live under the same mechanism.
    let names_its_own_namespace = inst.id.contains("://")
        || inst.id.starts_with("urn:")
        || inst
            .id
            .split_once(':')
            .is_some_and(|(prefix, _)| schema.prefixes.contains_key(prefix));
    if !names_its_own_namespace && let Some(scope) = &inst.scope {
        return Some(format!("{scope}/{}", inst.id));
    }
    Some(crate::linkml_resolve::resolve_reference_iri(
        schema, &inst.id,
    ))
}

/// Every identified record's minted IRI keyed by its id, across `sets` — the map a
/// reference target resolves through before falling back to
/// [`resolve_reference_iri`](crate::linkml_resolve::resolve_reference_iri),
/// so the cross-graph absence check prefers a record's real minted IRI
/// (scoping included) over a fabricated expansion, as the RDF emission
/// does.
pub fn instance_iris_by_id<'a>(
    schema: &SchemaDefinition,
    sets: &'a [InstanceSet],
) -> std::collections::BTreeMap<&'a str, String> {
    sets.iter()
        .flat_map(|set| &set.instances)
        .filter_map(|i| Some((i.id.as_str(), instance_iri_string(schema, i)?)))
        .collect()
}

/// The IRI a reference `target` denotes in a dataset: the record's
/// minted IRI from [`instance_iris_by_id`] when the dataset holds it
/// (scoping included), else the target's expansion against `schema`.
pub fn reference_target_iri(
    by_id: &std::collections::BTreeMap<&str, String>,
    schema: &SchemaDefinition,
    target: &str,
) -> String {
    by_id
        .get(target)
        .cloned()
        .unwrap_or_else(|| crate::linkml_resolve::resolve_reference_iri(schema, target))
}

/// The namespace a schema's instance minting expands bare ids under —
/// the default prefix's expansion, or the ontology IRI's fragment base.
/// Scoped records start with it too (their scope is itself minted under
/// it), so this is the ownership test a cross-graph resolution check
/// scopes references by. A record whose id names its own namespace (an
/// absolute-IRI id) can mint outside it.
pub fn instance_namespace(schema: &SchemaDefinition) -> String {
    crate::linkml_resolve::native_namespace(schema)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linkml::{ClassDefinition, SlotDefinition};

    /// A schema whose minting base is a declared default prefix.
    fn cellar_schema() -> SchemaDefinition {
        let mut schema = SchemaDefinition::new("cellar");
        schema.id = Some("https://example.org/cellar".to_string());
        schema.default_prefix = Some("cellar".to_string());
        schema.prefixes.insert(
            "cellar".to_string(),
            "https://example.org/cellar/".to_string(),
        );
        schema
    }

    #[test]
    fn empty_when_the_schema_has_no_individuals() {
        let schema = SchemaDefinition::new("s");
        assert!(InstanceSet::from_owl_annotations(&schema).is_empty());
    }

    /// A scheme-less value at a slot annotated `expand_against` reads
    /// as the record's base-slot value concatenated with the bare
    /// value, in the typed view and the display literals alike; values
    /// carrying a scheme or prefix stay as authored.
    #[test]
    fn bare_values_expand_against_the_records_declared_base() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/t\nname: t\ndefault_range: string\nclasses:\n  Bench:\n    \
             tree_root: true\n    attributes:\n      id: {identifier: true}\n      questions: \
             {range: Question, multivalued: true}\n  Question:\n    attributes:\n      id: \
             {identifier: true}\n      target_schema: {range: uri}\n      expected_anchors:\n        \
             range: uri\n        multivalued: true\n        annotations:\n          \
             expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nquestions:\n  - id: q1\n    target_schema: https://example.org/wine/\n    \
             expected_anchors:\n      - cabernet\n      - https://abs.example/x\n      - cat:aws\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let q1 = set
            .instances
            .iter()
            .find(|i| i.id == "q1")
            .expect("q1 loads");
        let anchors: Vec<String> = q1
            .slot_values
            .iter()
            .filter(|sv| sv.slot == "expected_anchors")
            .flat_map(|sv| &sv.values)
            .filter_map(|v| match v {
                InstanceValue::Scalar(s) => Some(scalar_to_display(s)),
                _ => None,
            })
            .collect();
        assert_eq!(
            anchors,
            vec![
                "https://example.org/wine/cabernet",
                "https://abs.example/x",
                "cat:aws"
            ],
            "the bare value expands; scheme- and prefix-carrying values stay authored"
        );
        assert!(
            q1.literals
                .iter()
                .any(|(_, v)| v == "https://example.org/wine/cabernet"),
            "the display literal shows the expanded form; got: {:?}",
            q1.literals
        );
        assert!(set.expansion_gaps.is_empty());
    }

    /// A record whose values are all fully spelled owes no base: no
    /// gap, whatever the base slot holds — out-of-namespace anchors are
    /// a supported authoring, not a defect.
    #[test]
    fn fully_spelled_values_need_no_base_and_report_no_gap() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/t\nname: t\ndefault_range: string\nclasses:\n  Bench:\n    \
             tree_root: true\n    attributes:\n      id: {identifier: true}\n      questions: \
             {range: Question, multivalued: true}\n  Question:\n    attributes:\n      id: \
             {identifier: true}\n      target_schema: {range: uri}\n      expected_anchors:\n        \
             range: uri\n        multivalued: true\n        annotations:\n          \
             expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nquestions:\n  - id: q1\n    expected_anchors:\n      - https://abs.example/x\n      - cat:aws\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.expansion_gaps.is_empty(),
            "no bare value, no gap; got: {:?}",
            set.expansion_gaps
        );
    }

    /// An empty-string base cannot expand anything and a null base is
    /// absence, reported as such — not as a wrong-typed value.
    #[test]
    fn empty_and_null_bases_are_reported_for_what_they_are() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/t\nname: t\ndefault_range: string\nclasses:\n  Bench:\n    \
             tree_root: true\n    attributes:\n      id: {identifier: true}\n      questions: \
             {range: Question, multivalued: true}\n  Question:\n    attributes:\n      id: \
             {identifier: true}\n      target_schema: {range: uri}\n      expected_anchors:\n        \
             range: uri\n        multivalued: true\n        annotations:\n          \
             expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nquestions:\n  - id: q_empty\n    target_schema: \"\"\n    \
             expected_anchors: [cabernet]\n  - id: q_null\n    target_schema: null\n    \
             expected_anchors: [merlot]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let reasons: Vec<(&str, ExpansionGapKind, Option<&str>)> = set
            .expansion_gaps
            .iter()
            .map(|g| (g.record.as_str(), g.kind.clone(), g.supplied_by.as_deref()))
            .collect();
        assert_eq!(
            reasons,
            vec![
                (
                    "q_empty",
                    ExpansionGapKind::UnusableBase("an empty value"),
                    None,
                ),
                (
                    "q_null",
                    ExpansionGapKind::UnusableBase("no value (nor does any containing record)"),
                    None,
                ),
            ],
            "the record's own defect and an exhausted chain name no supplier"
        );
    }

    /// A base supplied as the identifier key of a dict-keyed collection
    /// is a value like any other: expansion sees it.
    #[test]
    fn a_dict_key_identifier_supplies_the_base() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/t\nname: t\ndefault_range: string\nclasses:\n  Bench:\n    \
             tree_root: true\n    attributes:\n      id: {identifier: true}\n      questions: \
             {range: Question, multivalued: true, inlined: true}\n  Question:\n    attributes:\n      \
             qid: {identifier: true, range: uri}\n      expected_anchors:\n        range: uri\n        \
             multivalued: true\n        annotations:\n          expand_against: qid\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nquestions:\n  https://ns.example/q1/:\n    expected_anchors: [child]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let anchors: Vec<String> = set
            .instances
            .iter()
            .flat_map(|i| &i.slot_values)
            .filter(|sv| sv.slot == "expected_anchors")
            .flat_map(|sv| &sv.values)
            .filter_map(|v| match v {
                InstanceValue::Scalar(s) => Some(scalar_to_display(s)),
                _ => None,
            })
            .collect();
        assert_eq!(
            anchors,
            vec!["https://ns.example/q1/child"],
            "the dict key is the record's identifier value"
        );
        assert!(
            set.expansion_gaps.is_empty(),
            "got: {:?}",
            set.expansion_gaps
        );
    }

    /// The dict key stands in only for the identifier slot: a base slot
    /// that is not the identifier still gaps when absent — the
    /// collection key is not a wildcard base.
    #[test]
    fn the_dict_key_substitutes_only_for_the_identifier_base() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/t\nname: t\ndefault_range: string\nclasses:\n  Bench:\n    \
             tree_root: true\n    attributes:\n      id: {identifier: true}\n      questions: \
             {range: Question, multivalued: true, inlined: true}\n  Question:\n    attributes:\n      \
             qid: {identifier: true, range: uri}\n      target_schema: {range: uri}\n      \
             expected_anchors:\n        range: uri\n        multivalued: true\n        \
             annotations:\n          expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nquestions:\n  https://ns.example/q1/:\n    expected_anchors: [child]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            set.expansion_gaps
                .iter()
                .map(|g| g.kind.clone())
                .collect::<Vec<_>>(),
            vec![ExpansionGapKind::UnusableBase(
                "no value (nor does any containing record)"
            )],
            "the absent non-identifier base gaps; the dict key does not stand in"
        );
    }

    /// A schema-wide declaration governs the classes that carry the
    /// slot; a stray same-named *undeclared* field on another class is
    /// kept as authored, neither expanded nor gapped.
    #[test]
    fn an_undeclared_same_named_field_is_left_alone() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/t\nname: t\ndefault_range: string\nclasses:\n  Bench:\n    \
             tree_root: true\n    attributes:\n      id: {identifier: true}\n      notes: \
             {range: Note, multivalued: true}\n  Note:\n    attributes:\n      id: {identifier: \
             true}\n  Question:\n    attributes:\n      id: {identifier: true}\n      \
             target_schema: {range: uri}\n      expected_anchors:\n        range: uri\n        \
             multivalued: true\n        annotations:\n          expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nnotes:\n  - id: n1\n    expected_anchors: [aws]\n    target_schema: https://ns/\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let n1 = set.instances.iter().find(|i| i.id == "n1").expect("n1");
        let values: Vec<String> = n1
            .slot_values
            .iter()
            .filter(|sv| sv.slot == "expected_anchors")
            .flat_map(|sv| &sv.values)
            .filter_map(|v| match v {
                InstanceValue::Scalar(s) => Some(scalar_to_display(s)),
                _ => None,
            })
            .collect();
        assert_eq!(values, vec!["aws"], "the undeclared field is untouched");
        assert!(
            set.expansion_gaps.is_empty(),
            "got: {:?}",
            set.expansion_gaps
        );
    }

    /// At an expansion-declared class-ranged slot, a bare scheme-less
    /// value expands into the record's declared base and reads as an
    /// external reference into that namespace — never as an in-dataset
    /// reference — while CURIEs and absolute IRIs stay as authored.
    #[test]
    fn bare_values_at_a_class_ranged_anchor_slot_expand_to_external_references() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nprefixes:\n  cat: \
             https://example.org/catalog/\nclasses:\n  Benchmark:\n    tree_root: true\n    \
             slots: [id, questions]\n  CompetencyQuestionAnswer:\n    slots: [id, target_schema, \
             expected_anchors, numbered_anchors]\n  DomainRecord:\n    slots: [id]\n  \
             NumberedRecord:\n    attributes:\n      code: {identifier: true, range: integer}\n\
             slots:\n  id: {identifier: \
             true}\n  target_schema: {range: uri}\n  questions: {range: CompetencyQuestionAnswer, \
             multivalued: true}\n  expected_anchors:\n    range: DomainRecord\n    multivalued: \
             true\n    annotations:\n      expand_against: target_schema\n  numbered_anchors:\n    \
             range: NumberedRecord\n    multivalued: true\n    annotations:\n      \
             expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nquestions:\n  - id: q1\n    target_schema: https://ns.example/wine/\n    \
             expected_anchors:\n      - cabernet\n      - cat:aws\n      - https://abs.example/x\n    \
             numbered_anchors:\n      - 42\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let q1 = set.instances.iter().find(|i| i.id == "q1").expect("q1");
        let external: Vec<&str> = q1
            .references
            .iter()
            .filter(|r| r.external)
            .map(|r| r.target.as_str())
            .collect();
        assert!(
            external.contains(&"https://ns.example/wine/cabernet")
                && external.contains(&"https://ns.example/wine/42"),
            "a bare anchor, a string or an integer, expands into the declared namespace; \
             got: {external:?}"
        );
        assert!(
            external.contains(&"cat:aws") && external.contains(&"https://abs.example/x"),
            "spelled anchors stay as authored; got: {external:?}"
        );
        assert!(
            set.expansion_gaps.is_empty(),
            "got: {:?}",
            set.expansion_gaps
        );
    }

    /// At a class-ranged anchor slot with no usable base, only a bare
    /// scheme-less value is a gap: fully spelled anchors are the
    /// supported out-of-namespace authoring and owe nothing.
    #[test]
    fn class_ranged_anchors_gap_only_on_bare_values() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nprefixes:\n  cat: \
             https://example.org/catalog/\nclasses:\n  Benchmark:\n    tree_root: true\n    \
             slots: [id, questions]\n  CompetencyQuestionAnswer:\n    slots: [id, target_schema, \
             expected_anchors]\n  DomainRecord:\n    slots: [id]\nslots:\n  id: {identifier: \
             true}\n  target_schema: {range: uri}\n  questions: {range: CompetencyQuestionAnswer, \
             multivalued: true}\n  expected_anchors:\n    range: DomainRecord\n    multivalued: \
             true\n    annotations:\n      expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nquestions:\n  - id: q_spelled\n    expected_anchors: [cat:aws, \
             https://abs.example/x]\n  - id: q_bare\n    expected_anchors: [cabernet]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            set.expansion_gaps
                .iter()
                .map(|g| g.record.as_str())
                .collect::<Vec<_>>(),
            vec!["q_bare"],
            "the bare anchor gaps; the spelled ones owe no base"
        );
    }

    /// A base that does not form an absolute IRI cannot make a
    /// class-ranged anchor external, so the value stays as authored and
    /// the gap says why — never a fabricated in-dataset reference.
    #[test]
    fn a_relative_base_gaps_instead_of_minting_an_internal_reference() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nclasses:\n  \
             Benchmark:\n    tree_root: true\n    slots: [id, questions]\n  \
             CompetencyQuestionAnswer:\n    slots: [id, target_schema, expected_anchors]\n  \
             DomainRecord:\n    slots: [id]\nslots:\n  id: {identifier: true}\n  target_schema: \
             {range: uri}\n  questions: {range: CompetencyQuestionAnswer, multivalued: true}\n  \
             expected_anchors:\n    range: DomainRecord\n    multivalued: true\n    \
             annotations:\n      expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nquestions:\n  - id: q1\n    target_schema: wine/\n    expected_anchors: \
             [cabernet]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            set.expansion_gaps
                .iter()
                .map(|g| g.kind.clone())
                .collect::<Vec<_>>(),
            vec![ExpansionGapKind::UnusableBase(
                "a base that does not form an absolute IRI"
            )],
            "the relative base is the reported defect"
        );
        let q1 = set.instances.iter().find(|i| i.id == "q1").expect("q1");
        assert!(
            q1.slot_values
                .iter()
                .filter(|sv| sv.slot == "expected_anchors")
                .flat_map(|sv| &sv.values)
                .any(
                    |v| matches!(v, InstanceValue::Reference { target, .. } if target == "cabernet")
                ),
            "the value stays as authored, not concatenated into a phantom name"
        );
    }

    /// An inline record at a bound class-ranged slot is one finding per
    /// record, whatever the authoring spelling; a mapping at a bound
    /// scalar slot is a kind mismatch, not an inline record, and gets no
    /// expansion finding at all.
    #[test]
    fn inline_records_at_bound_slots_are_counted_per_record() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nclasses:\n  \
             Benchmark:\n    tree_root: true\n    slots: [id, questions]\n  \
             CompetencyQuestionAnswer:\n    slots: [id, target_schema, expected_anchors, \
             note]\n  DomainRecord:\n    slots: [id]\nslots:\n  id: {identifier: true}\n  \
             target_schema: {range: uri}\n  questions: {range: CompetencyQuestionAnswer, \
             multivalued: true}\n  note:\n    range: uri\n    annotations:\n      \
             expand_against: target_schema\n  expected_anchors:\n    range: DomainRecord\n    \
             multivalued: true\n    annotations:\n      expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nquestions:\n  - id: q_list\n    target_schema: https://ns.example/\n    \
             expected_anchors:\n      - {id: a}\n      - {id: b}\n  - id: q_scalar\n    \
             target_schema: https://ns.example/\n    note: {oops: 1}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let inline: Vec<&str> = set
            .expansion_gaps
            .iter()
            .filter(|g| g.kind == ExpansionGapKind::InlineRecord)
            .map(|g| g.record.as_str())
            .collect();
        assert_eq!(
            inline,
            vec!["q_list"],
            "one finding per claiming record and slot, whatever the spelling; got: {:?}",
            set.expansion_gaps
        );
        assert!(
            !set.expansion_gaps.iter().any(|g| g.record == "q_scalar"),
            "a mapping at a scalar slot is a kind mismatch, not an expansion finding; got: {:?}",
            set.expansion_gaps
        );

        let dict: serde_norway::Value = serde_norway::from_str(
            "id: b1\nquestions:\n  - id: q_dict\n    target_schema: https://ns.example/\n    \
             expected_anchors:\n      a: {}\n      b: {}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &dict);
        assert_eq!(
            set.expansion_gaps
                .iter()
                .map(|g| (g.record.as_str(), g.kind.clone()))
                .collect::<Vec<_>>(),
            vec![("q_dict", ExpansionGapKind::InlineRecord)],
            "the dict spelling is the same one finding; got: {:?}",
            set.expansion_gaps
        );
    }

    #[test]
    fn a_container_with_no_identifier_expands_its_own_values() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nclasses:\n  \
             Benchmark:\n    tree_root: true\n    slots: [target_schema, pick, homepage, \
             numbered, first]\n  DomainRecord:\n    slots: [id]\n  Other:\n    slots: [id]\n  \
             Numbered:\n    attributes:\n      n: {identifier: true, range: integer}\nslots:\n  \
             id: {identifier: true}\n  target_schema: {range: uri}\n  pick:\n    any_of: \
             [{range: DomainRecord}, {range: Other}]\n    annotations:\n      expand_against: \
             target_schema\n  homepage:\n    range: uri\n    annotations:\n      \
             expand_against: target_schema\n  numbered:\n    range: Numbered\n    \
             multivalued: true\n    annotations:\n      expand_against: target_schema\n  \
             first:\n    range: Numbered\n    annotations:\n      expand_against: \
             target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "target_schema: https://ns.example/\npick: cabernet\nnumbered: [7]\nfirst: 8\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let vessel = set
            .vessel
            .as_ref()
            .expect("the container's fields are read");
        assert_eq!(
            vessel.values_at("pick").collect::<Vec<_>>(),
            vec![&InstanceValue::Reference {
                target: "https://ns.example/cabernet".into(),
                held: false,
                written: ValueShape::String,
            }],
            "a bare id at the container's union expands against its base"
        );
        assert_eq!(
            ["numbered", "first"]
                .into_iter()
                .flat_map(|slot| vessel.values_at(slot).map(value_display))
                .collect::<Vec<_>>(),
            ["https://ns.example/7", "https://ns.example/8"],
            "a number citing a record named by an integer expands as an id does, in a list \
             and alone"
        );
        assert_eq!(
            set.external_references,
            vec![],
            "a container that is no record emits no edge to leave the dataset by"
        );

        let missing: serde_norway::Value =
            serde_norway::from_str("pick: cabernet\nhomepage: home\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &missing);
        assert_eq!(
            set.expansion_gaps
                .iter()
                .map(|g| (g.record.as_str(), g.slot.as_str()))
                .collect::<Vec<_>>(),
            vec![(DATASET, "homepage"), (DATASET, "pick")],
            "the container's own fields report their gaps as a record's do"
        );
    }

    /// A bound class-ranged slot carried by the `tree_root` itself reads
    /// exactly as it would on a nested record: bare values expand into
    /// external references, and an unusable base gaps against the root
    /// record.
    #[test]
    fn root_carried_anchor_slots_expand_like_nested_ones() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nclasses:\n  \
             Benchmark:\n    tree_root: true\n    slots: [id, target_schema, expected_anchors]\n  \
             DomainRecord:\n    slots: [id]\nslots:\n  id: {identifier: true}\n  target_schema: \
             {range: uri}\n  expected_anchors:\n    range: DomainRecord\n    multivalued: true\n    \
             annotations:\n      expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\ntarget_schema: https://ns.example/\nexpected_anchors: [cabernet]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let root = set.instances.iter().find(|i| i.id == "b1").expect("root");
        assert!(
            root.references
                .iter()
                .any(|r| r.target == "https://ns.example/cabernet" && r.external),
            "the root's bare anchor expands to an external reference; got: {:?}",
            root.references
        );

        let missing: serde_norway::Value =
            serde_norway::from_str("id: b1\nexpected_anchors: [cabernet]\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &missing);
        assert_eq!(
            set.expansion_gaps
                .iter()
                .map(|g| (g.record.as_str(), g.kind.clone()))
                .collect::<Vec<_>>(),
            vec![(
                "b1",
                ExpansionGapKind::UnusableBase("no value (nor does any containing record)")
            )],
            "the root record owns its gap, worded as the exhausted chain it is"
        );
    }

    /// The root parity covers every value shape: a single-valued bound
    /// slot expands its bare string, and the dict spelling of inline
    /// records is one finding, exactly as on a nested record.
    #[test]
    fn root_parity_covers_single_values_and_dict_spellings() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nclasses:\n  \
             Benchmark:\n    tree_root: true\n    slots: [id, target_schema, primary_anchor, \
             expected_anchors]\n  DomainRecord:\n    slots: [id]\nslots:\n  id: {identifier: \
             true}\n  target_schema: {range: uri}\n  primary_anchor:\n    range: DomainRecord\n    \
             annotations:\n      expand_against: target_schema\n  expected_anchors:\n    range: \
             DomainRecord\n    multivalued: true\n    annotations:\n      expand_against: \
             target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\ntarget_schema: https://ns.example/\nprimary_anchor: cabernet\n\
             expected_anchors:\n  merlot: {}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let root = set.instances.iter().find(|i| i.id == "b1").expect("root");
        assert!(
            root.references
                .iter()
                .any(|r| r.target == "https://ns.example/cabernet"),
            "the single-valued bare anchor expands; got: {:?}",
            root.references
        );
        assert_eq!(
            set.expansion_gaps
                .iter()
                .map(|g| (g.slot.as_str(), g.kind.clone()))
                .collect::<Vec<_>>(),
            vec![("expected_anchors", ExpansionGapKind::InlineRecord)],
            "the dict-spelled inline record is one finding"
        );
    }

    /// A benchmark states its base once and holds many questions: a
    /// record that supplies no base of its own resolves it from the
    /// nearest containing record that does, so anchors on nested
    /// records expand against the container's declared namespace.
    #[test]
    fn a_nested_records_base_resolves_from_its_container() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nclasses:\n  \
             Benchmark:\n    tree_root: true\n    slots: [id, target_schema, questions]\n  \
             CompetencyQuestionAnswer:\n    slots: [id, expected_anchors]\n  DomainRecord:\n    \
             slots: [id]\nslots:\n  id: {identifier: true}\n  target_schema: {range: uri}\n  \
             questions: {range: CompetencyQuestionAnswer, multivalued: true}\n  \
             expected_anchors:\n    range: DomainRecord\n    multivalued: true\n    \
             annotations:\n      expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\ntarget_schema: https://ns.example/wine/\nquestions:\n  - id: q1\n    \
             expected_anchors: [cabernet, cat:aws]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let q1 = set.instances.iter().find(|i| i.id == "q1").expect("q1");
        assert!(
            q1.references
                .iter()
                .any(|r| r.target == "https://ns.example/wine/cabernet" && r.external),
            "the question's bare anchor expands against the benchmark's base; got: {:?}",
            q1.references
        );
        assert!(
            set.expansion_gaps.is_empty(),
            "got: {:?}",
            set.expansion_gaps
        );
    }

    /// The record's own base wins over a container's, and a base absent
    /// at every level is one gap saying so.
    #[test]
    fn the_nearest_base_wins_and_a_baseless_chain_gaps_once() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nclasses:\n  \
             Benchmark:\n    tree_root: true\n    slots: [id, target_schema, questions]\n  \
             CompetencyQuestionAnswer:\n    slots: [id, target_schema, expected_anchors]\n  \
             DomainRecord:\n    slots: [id]\nslots:\n  id: {identifier: true}\n  target_schema: \
             {range: uri}\n  questions: {range: CompetencyQuestionAnswer, multivalued: true}\n  \
             expected_anchors:\n    range: DomainRecord\n    multivalued: true\n    \
             annotations:\n      expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\ntarget_schema: https://outer.example/\nquestions:\n  - id: q_own\n    \
             target_schema: https://inner.example/\n    expected_anchors: [cabernet]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let q = set
            .instances
            .iter()
            .find(|i| i.id == "q_own")
            .expect("q_own");
        assert!(
            q.references
                .iter()
                .any(|r| r.target == "https://inner.example/cabernet"),
            "the record's own base wins over the container's; got: {:?}",
            q.references
        );

        let bare: serde_norway::Value = serde_norway::from_str(
            "id: b2\nquestions:\n  - id: q_none\n    expected_anchors: [merlot]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &bare);
        assert_eq!(
            set.expansion_gaps
                .iter()
                .map(|g| (g.record.as_str(), g.kind.clone()))
                .collect::<Vec<_>>(),
            vec![(
                "q_none",
                ExpansionGapKind::UnusableBase("no value (nor does any containing record)")
            )],
            "a chain with no base anywhere is one gap naming the whole chain"
        );
    }

    /// The containment walk reads each ancestor's base candidate for
    /// what it is: a null is absent and the walk continues past it, a
    /// list or an empty string is present-but-unusable and stops the
    /// walk with its own reason.
    #[test]
    fn the_containment_walk_classifies_each_ancestors_base() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nclasses:\n  \
             Benchmark:\n    tree_root: true\n    slots: [id, target_schema, sections]\n  \
             Section:\n    slots: [id, target_schema, questions]\n  \
             CompetencyQuestionAnswer:\n    slots: [id, expected_anchors]\n  DomainRecord:\n    \
             slots: [id]\nslots:\n  id: {identifier: true}\n  target_schema: {range: uri}\n  \
             sections: {range: Section, multivalued: true}\n  questions: {range: \
             CompetencyQuestionAnswer, multivalued: true}\n  expected_anchors:\n    range: \
             DomainRecord\n    multivalued: true\n    annotations:\n      expand_against: \
             target_schema\n",
        )
        .expect("schema");
        let load = |data: &str| {
            let data: serde_norway::Value = serde_norway::from_str(data).expect("data");
            InstanceSet::from_linkml_data(&schema, &data)
        };

        // A null mid-chain is absence: the walk continues to the root's base.
        let set = load(
            "id: b1\ntarget_schema: https://outer.example/\nsections:\n  - id: s1\n    \
             target_schema: null\n    questions:\n      - id: q1\n        expected_anchors: [cabernet]\n",
        );
        let q1 = set.instances.iter().find(|i| i.id == "q1").expect("q1");
        assert!(
            q1.references
                .iter()
                .any(|r| r.target == "https://outer.example/cabernet"),
            "a null base mid-chain is absence, not a stop; got: {:?}",
            q1.references
        );
        assert!(
            set.expansion_gaps.is_empty(),
            "got: {:?}",
            set.expansion_gaps
        );

        // A list where the base should be stops the walk with its reason.
        let set = load(
            "id: b1\ntarget_schema: [https://a.example/, https://b.example/]\nsections:\n  - id: \
             s1\n    questions:\n      - id: q1\n        expected_anchors: [cabernet]\n",
        );
        assert_eq!(
            set.expansion_gaps
                .iter()
                .map(|g| (g.kind.clone(), g.supplied_by.as_deref()))
                .collect::<Vec<_>>(),
            vec![(
                ExpansionGapKind::UnusableBase("a list where a single value is needed"),
                Some("b1")
            )],
            "a present-but-list ancestor base is the reported defect, naming its supplier"
        );

        // An empty string cannot expand anything, silently least of all.
        let set = load(
            "id: b1\ntarget_schema: \"\"\nsections:\n  - id: s1\n    questions:\n      - id: \
             q1\n        expected_anchors: [cabernet]\n",
        );
        assert_eq!(
            set.expansion_gaps
                .iter()
                .map(|g| (g.kind.clone(), g.supplied_by.as_deref()))
                .collect::<Vec<_>>(),
            vec![(ExpansionGapKind::UnusableBase("an empty value"), Some("b1"))],
            "a present-but-empty ancestor base is the reported defect, naming its supplier"
        );
    }

    /// A containing record supplied as a dict-keyed collection entry
    /// authors its identifier as the key: the walk reads that key as
    /// the record's base exactly as the record's own resolution would,
    /// so descendants expand against it.
    #[test]
    fn a_containing_dict_keys_identifier_supplies_the_base() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nclasses:\n  \
             Bench:\n    tree_root: true\n    attributes:\n      id: {identifier: true}\n      \
             sections: {range: Section, multivalued: true, inlined: true}\n  Section:\n    \
             attributes:\n      target_schema: {identifier: true, range: uri}\n      questions: \
             {range: Question, multivalued: true, inlined: true}\n  Question:\n    \
             attributes:\n      id: {identifier: true}\n      expected_anchors:\n        range: \
             DomainRecord\n        multivalued: true\n        annotations:\n          \
             expand_against: target_schema\n  DomainRecord:\n    attributes:\n      id: \
             {identifier: true}\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nsections:\n  https://ns.example/wine/:\n    questions:\n      - id: \
             q1\n        expected_anchors: [cabernet]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.expansion_gaps.is_empty(),
            "got: {:?}",
            set.expansion_gaps
        );
        let q1 = set.instances.iter().find(|i| i.id == "q1").expect("q1");
        assert!(
            q1.references
                .iter()
                .any(|r| r.target == "https://ns.example/wine/cabernet"),
            "the dict key is the section's identifier base; got: {:?}",
            q1.references
        );
    }

    /// Only a slot a containing record's class carries can supply a
    /// base through the walk: a stray same-named field on an ancestor
    /// is undeclared data, and the chain reads as exhausted.
    #[test]
    fn a_containing_records_stray_field_is_no_base() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nclasses:\n  \
             Bench:\n    tree_root: true\n    slots: [id, questions]\n  Question:\n    slots: \
             [id, target_schema, expected_anchors]\n  DomainRecord:\n    slots: [id]\nslots:\n  \
             id: {identifier: true}\n  questions: {range: Question, multivalued: true}\n  \
             target_schema: {range: uri}\n  expected_anchors:\n    range: DomainRecord\n    \
             multivalued: true\n    annotations:\n      expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\ntarget_schema: https://ns.example/wine/\nquestions:\n  - id: q1\n    \
             expected_anchors: [cabernet]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            set.expansion_gaps
                .iter()
                .map(|g| (g.record.as_str(), g.kind.clone()))
                .collect::<Vec<_>>(),
            vec![(
                "q1",
                ExpansionGapKind::UnusableBase("no value (nor does any containing record)")
            )],
            "the root's undeclared field does not feed the walk"
        );
        let q1 = set.instances.iter().find(|i| i.id == "q1").expect("q1");
        assert!(
            !q1.references
                .iter()
                .any(|r| r.target == "https://ns.example/wine/cabernet"),
            "no expansion happened; got: {:?}",
            q1.references
        );
    }

    /// The metadata card reads the root's scalars through the same
    /// expansion its record view gets, so one page cannot show two
    /// spellings of the same value.
    #[test]
    fn root_metadata_shows_the_expanded_form() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/t\nname: t\ndefault_range: string\nclasses:\n  Bench:\n    \
             tree_root: true\n    attributes:\n      id: {identifier: true}\n      target_schema: \
             {range: uri}\n      unconnected:\n        range: uri\n        multivalued: true\n        \
             annotations:\n          expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\ntarget_schema: https://ns.example/\nunconnected: [aws, https://abs.example/x]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let joined = set
            .metadata
            .iter()
            .find(|(k, _)| k == "unconnected")
            .map(|(_, v)| v.clone())
            .expect("metadata row");
        assert_eq!(
            joined, "https://ns.example/aws, https://abs.example/x",
            "bare values expand on the card; fully spelled ones stay as authored"
        );
    }

    /// A record that cannot supply its base — no value at the base
    /// slot, or several — leaves its bare values as authored and
    /// reports the gap, once per record and slot.
    #[test]
    fn a_record_without_a_usable_base_keeps_bare_values_and_reports_the_gap() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/t\nname: t\ndefault_range: string\nclasses:\n  Bench:\n    \
             tree_root: true\n    attributes:\n      id: {identifier: true}\n      questions: \
             {range: Question, multivalued: true}\n  Question:\n    attributes:\n      id: \
             {identifier: true}\n      target_schema: {range: uri, multivalued: true}\n      \
             expected_anchors:\n        range: uri\n        multivalued: true\n        \
             annotations:\n          expand_against: target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nquestions:\n  - id: q_missing\n    expected_anchors: [cabernet, merlot]\n  \
             - id: q_double\n    target_schema: [https://a.example/, https://b.example/]\n    \
             expected_anchors: [cabernet]\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        for id in ["q_missing", "q_double"] {
            let record = set.instances.iter().find(|i| i.id == id).expect("loads");
            let anchors: Vec<String> = record
                .slot_values
                .iter()
                .filter(|sv| sv.slot == "expected_anchors")
                .flat_map(|sv| &sv.values)
                .filter_map(|v| match v {
                    InstanceValue::Scalar(s) => Some(scalar_to_display(s)),
                    _ => None,
                })
                .collect();
            assert!(
                anchors.iter().all(|a| !a.starts_with("https://")),
                "`{id}`'s bare values stay as authored; got: {anchors:?}"
            );
        }
        assert_eq!(
            set.expansion_gaps
                .iter()
                .map(|g| (g.record.as_str(), g.slot.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("q_double", "expected_anchors"),
                ("q_missing", "expected_anchors")
            ],
            "each unexpandable record reports one gap naming the slot"
        );
    }

    /// A `tree_root` container schema whose slots are typed collections of
    /// records — the canonical LinkML instance-data shape the reader ingests.
    const WINE_SCHEMA: &str = "\
name: WineCatalog
classes:
  WineCatalog:
    tree_root: true
    attributes:
      title:
        range: string
      description:
        range: string
      wines:
        range: Wine
        multivalued: true
      wineries:
        range: Winery
        multivalued: true
  Wine:
    attributes:
      id:
        identifier: true
      name:
        range: string
      color:
        range: string
      produced_by:
        range: Winery
  Winery:
    attributes:
      id:
        identifier: true
      name:
        range: string
";

    fn wine_schema() -> SchemaDefinition {
        serde_norway::from_str(WINE_SCHEMA).expect("parse wine schema")
    }

    /// A schema shaped like a provenance layer whose acts and states point at
    /// each other through `any_of` class unions with no outer `range:` — the
    /// polymorphic-range case. `qualifies` is never narrowed; `hasInput` is
    /// narrowed per subclass, once to a scalar range and once to a smaller
    /// union.
    const UNION_SCHEMA: &str = "\
name: provenance
default_range: string
slots:
  hasInput:
    multivalued: true
    any_of:
      - range: Question
      - range: SourceDocument
  qualifies:
    any_of:
      - range: Claim
      - range: Method
classes:
  ProvenanceRecord:
    tree_root: true
    attributes:
      acts: {range: Act, multivalued: true}
      searches: {range: LiteratureSearch, multivalued: true}
      extractions: {range: Extraction, multivalued: true}
      states: {range: State, multivalued: true}
      questions: {range: Question, multivalued: true}
      docs: {range: SourceDocument, multivalued: true}
      claims: {range: Claim, multivalued: true}
      hypotheses: {range: Hypothesis, multivalued: true}
      methods: {range: Method, multivalued: true}
  Act:
    attributes:
      id: {identifier: true}
    slots: [hasInput]
  LiteratureSearch:
    is_a: Act
    slot_usage:
      hasInput: {range: Question}
  Extraction:
    is_a: Act
    slot_usage:
      hasInput:
        any_of:
          - range: SourceDocument
          - range: Question
  State:
    attributes:
      id: {identifier: true}
    slots: [qualifies]
  Question:
    attributes:
      id: {identifier: true}
  SourceDocument:
    attributes:
      id: {identifier: true}
  Claim:
    attributes:
      id: {identifier: true}
  Hypothesis:
    is_a: Claim
  Method:
    attributes:
      id: {identifier: true}
";

    /// Parse a fixture the way the reader delivers a schema: names back-filled
    /// from their map keys. Deserializing the literal alone leaves every
    /// `name` empty, which is not a shape production code ever sees.
    fn union_schema() -> SchemaDefinition {
        let mut schema: SchemaDefinition =
            serde_norway::from_str(UNION_SCHEMA).expect("parse union schema");
        let named: Vec<(String, ClassDefinition)> = schema
            .classes
            .iter()
            .map(|(key, class)| {
                let mut c = class.clone();
                c.name = key.clone();
                (key.clone(), c)
            })
            .collect();
        schema.classes = named.into_iter().collect();
        schema
    }

    fn union_set(yaml: &str) -> InstanceSet {
        let data: serde_norway::Value = serde_norway::from_str(yaml).expect("parse data");
        InstanceSet::from_linkml_data(&union_schema(), &data)
    }

    fn find<'a>(set: &'a InstanceSet, id: &str) -> &'a Instance {
        set.instances
            .iter()
            .find(|i| i.id == id)
            .unwrap_or_else(|| {
                panic!(
                    "no record `{id}`; available: {:?}",
                    set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
                )
            })
    }

    const UNION_DATA: &str = "\
acts:
  - {id: a1, hasInput: [q1, d1]}
states:
  - {id: s1, qualifies: c1}
questions:
  - {id: q1}
docs:
  - {id: d1}
claims:
  - {id: c1}
";

    /// A container that is a real domain individual — it declares an
    /// identifier — in the shape an estate's `Enterprise` root takes.
    const ROOT_SCHEMA: &str = "\
name: estate
default_range: string
classes:
  Enterprise:
    tree_root: true
    attributes:
      id: {identifier: true}
      name: {range: string}
      deployments: {range: Deployment, multivalued: true}
  Deployment:
    attributes:
      id: {identifier: true}
";

    fn root_schema(with_identifier: bool) -> SchemaDefinition {
        let mut schema: SchemaDefinition =
            serde_norway::from_str(ROOT_SCHEMA).expect("parse root schema");
        let named: Vec<(String, ClassDefinition)> = schema
            .classes
            .iter()
            .map(|(key, class)| {
                let mut c = class.clone();
                c.name = key.clone();
                (key.clone(), c)
            })
            .collect();
        schema.classes = named.into_iter().collect();
        if !with_identifier {
            // A pure vessel: same container, no identifier slot.
            let root = schema.classes.get_mut("Enterprise").expect("Enterprise");
            root.attributes.remove("id");
        }
        schema
    }

    const ROOT_DATA: &str = "\
id: acme
name: Acme Corp
deployments:
  - {id: d1}
  - {id: d2}
";

    /// A schema whose records can point outside their own dataset, in the
    /// shape a cross-graph reference takes: a declared prefix for the other
    /// graph, plus bare ids for records in this one.
    const XREF_SCHEMA: &str = "\
id: https://example.org/estate
name: estate
default_range: string
prefixes:
  catalog: https://example.org/catalog/
classes:
  Root:
    tree_root: true
    attributes:
      deployments: {range: Deployment, multivalued: true}
      providers: {range: Provider, multivalued: true}
  Deployment:
    attributes:
      id: {identifier: true}
      on_provider: {range: Provider}
  Provider:
    attributes:
      id: {identifier: true}
";

    fn xref_set(yaml: &str) -> InstanceSet {
        let mut schema: SchemaDefinition =
            serde_norway::from_str(XREF_SCHEMA).expect("parse xref schema");
        let named: Vec<(String, ClassDefinition)> = schema
            .classes
            .iter()
            .map(|(k, c)| {
                let mut c = c.clone();
                c.name = k.clone();
                (k.clone(), c)
            })
            .collect();
        schema.classes = named.into_iter().collect();
        let data: serde_norway::Value = serde_norway::from_str(yaml).expect("parse data");
        InstanceSet::from_linkml_data(&schema, &data)
    }

    #[test]
    fn a_curie_against_a_declared_prefix_is_an_external_reference() {
        let set = xref_set("deployments:\n  - {id: d1, on_provider: 'catalog:aws'}\n");
        let d1 = set.instances.iter().find(|i| i.id == "d1").expect("d1");
        let r = d1.references.first().expect("a reference");
        assert!(
            r.external,
            "a CURIE against a declared prefix points outside this dataset; got: {r:?}"
        );
        assert!(
            set.external_references
                .iter()
                .any(|e| e.target == "catalog:aws" && e.referrer == "d1"),
            "and it is summarized rather than passing silently; got: {:?}",
            set.external_references
        );
    }

    #[test]
    fn an_absolute_iri_is_an_external_reference() {
        let set =
            xref_set("deployments:\n  - {id: d1, on_provider: 'https://other.example/aws'}\n");
        let r = set
            .instances
            .iter()
            .find(|i| i.id == "d1")
            .and_then(|i| i.references.first())
            .expect("a reference");
        assert!(r.external, "an absolute IRI is outside by construction");
    }

    #[test]
    fn a_urn_is_an_external_reference() {
        // `urn:` is an absolute IRI scheme everywhere else names are
        // resolved (`expand_curie`, instance minting), so classifying it
        // as a bare id here would make a URN anchor a false dangling
        // error and hide it from cross-graph resolution.
        let set = xref_set("deployments:\n  - {id: d1, on_provider: 'urn:uuid:1234'}\n");
        let r = set
            .instances
            .iter()
            .find(|i| i.id == "d1")
            .and_then(|i| i.references.first())
            .expect("a reference");
        assert!(r.external, "a URN points outside this dataset");
        assert!(
            set.external_references
                .iter()
                .any(|e| e.target == "urn:uuid:1234"),
            "and it is summarized; got: {:?}",
            set.external_references
        );
    }

    #[test]
    fn a_bare_id_is_not_external_even_when_it_names_no_record() {
        // The distinction this slice adds must not swallow the existing
        // dangling case: a bare id is a promise about *this* dataset.
        let set = xref_set("deployments:\n  - {id: d1, on_provider: nope}\n");
        let r = set
            .instances
            .iter()
            .find(|i| i.id == "d1")
            .and_then(|i| i.references.first())
            .expect("a reference");
        assert!(!r.external, "a bare id stays an intra-dataset reference");
        assert!(
            set.external_references.is_empty(),
            "and is not summarized as external; got: {:?}",
            set.external_references
        );
    }

    #[test]
    fn the_summary_names_every_cross_graph_target_and_its_referrer() {
        let set = xref_set(
            "deployments:\n  - {id: d1, on_provider: 'catalog:aws'}\n  \
             - {id: d2, on_provider: 'https://other.example/gcp'}\n",
        );
        let summary = set
            .external_reference_summary(usize::MAX)
            .expect("references leave the dataset, so there is a summary");
        assert!(
            summary.starts_with("2 cross-graph reference(s)"),
            "it leads with how many edges go unchecked; got: {summary}"
        );
        assert_eq!(
            summary.lines().count(),
            3,
            "a heading and one line per reference, nothing counted as unlisted; got: {summary}"
        );
        for expected in [
            "`d1` references `catalog:aws` via `on_provider`",
            "`d2` references `https://other.example/gcp` via `on_provider`",
        ] {
            assert!(
                summary.contains(expected),
                "an unresolvable target stays visible: expected {expected} in {summary}"
            );
        }
    }

    #[test]
    fn a_limited_summary_names_the_first_references_and_counts_the_rest() {
        let set = xref_set(
            "deployments:\n  - {id: d1, on_provider: 'catalog:aws'}\n  \
             - {id: d2, on_provider: 'catalog:gcp'}\n  \
             - {id: d3, on_provider: 'catalog:azure'}\n",
        );
        let summary = set
            .external_reference_summary(1)
            .expect("references leave the dataset, so there is a summary");
        let lines: Vec<&str> = summary.lines().collect();
        assert_eq!(
            lines.len(),
            3,
            "heading, one listed, one count; got: {summary}"
        );
        assert!(
            lines[0].starts_with("3 cross-graph reference(s)"),
            "the heading counts every reference, listed or not; got: {summary}"
        );
        assert!(
            lines[1].contains("`d1`") && lines[1].contains("`catalog:aws`"),
            "the listed reference is the first in referrer order; got: {summary}"
        );
        assert!(
            lines[2].contains(" 2 more"),
            "the unlisted ones are counted; got: {summary}"
        );
    }

    #[test]
    fn a_dataset_with_no_cross_graph_edges_has_no_summary() {
        let set =
            xref_set("providers:\n  - {id: aws}\ndeployments:\n  - {id: d1, on_provider: aws}\n");
        assert!(
            set.external_reference_summary(usize::MAX).is_none(),
            "silence is right when nothing leaves the dataset"
        );
    }

    #[test]
    fn an_undeclared_prefix_is_not_treated_as_external() {
        // `mystery:` is not in the schema's prefixes, so this is a typo in a
        // bare id rather than a deliberate cross-graph link — it must stay
        // dangling-checked rather than being waved through.
        let set = xref_set("deployments:\n  - {id: d1, on_provider: 'mystery:aws'}\n");
        let r = set
            .instances
            .iter()
            .find(|i| i.id == "d1")
            .and_then(|i| i.references.first())
            .expect("a reference");
        assert!(
            !r.external,
            "an undeclared prefix is not a licence to skip checks"
        );
    }

    /// Two roots holding disjoint collections — the shape all four consumers
    /// described: a scoped estate root and a shared reference root.
    const TWO_ROOT_SCHEMA: &str = "
id: https://example.org/estate
name: estate
default_prefix: estate
prefixes:
  estate: https://example.org/estate/
default_range: string
classes:
  Enterprise:
    tree_root: true
    attributes:
      id: {identifier: true}
      deployments: {range: Deployment, multivalued: true}
  ProviderCatalog:
    tree_root: true
    attributes:
      id: {identifier: true}
      providers: {range: Provider, multivalued: true}
  Deployment:
    attributes:
      id: {key: true}
  Provider:
    attributes:
      id: {key: true}
";

    fn two_root_set(yaml: &str) -> InstanceSet {
        let mut schema: SchemaDefinition =
            serde_norway::from_str(TWO_ROOT_SCHEMA).expect("parse two-root schema");
        let named: Vec<(String, ClassDefinition)> = schema
            .classes
            .iter()
            .map(|(k, c)| {
                let mut c = c.clone();
                c.name = k.clone();
                (k.clone(), c)
            })
            .collect();
        schema.classes = named.into_iter().collect();
        let data: serde_norway::Value = serde_norway::from_str(yaml).expect("parse data");
        InstanceSet::from_linkml_data(&schema, &data)
    }

    #[test]
    fn each_dataset_is_read_against_the_root_its_keys_conform_to() {
        // `Enterprise` sorts before `ProviderCatalog`, so reading a catalogue
        // against the first root by sort order is exactly the old bug.
        let catalog = two_root_set("id: aws-catalog\nproviders:\n  - id: aws\n  - id: gcp\n");
        assert_eq!(
            catalog.root.as_deref(),
            Some("ProviderCatalog"),
            "the catalogue's keys name ProviderCatalog; got: {:?}",
            catalog.root
        );
        let ids: Vec<&str> = catalog.instances.iter().map(|i| i.id.as_str()).collect();
        assert!(
            ids.contains(&"aws") && ids.contains(&"gcp"),
            "and its records are read, not silently dropped; got: {ids:?}"
        );

        let estate = two_root_set("id: acme\ndeployments:\n  - id: d1\n");
        assert_eq!(
            estate.root.as_deref(),
            Some("Enterprise"),
            "and an estate file still reads as Enterprise"
        );
    }

    /// The schema, with `catalog:` declared, that both halves of the
    /// reference/scoped split resolve against.
    fn two_root_schema_with_catalog_prefix() -> SchemaDefinition {
        let mut schema: SchemaDefinition =
            serde_norway::from_str(TWO_ROOT_SCHEMA).expect("parse two-root schema");
        schema.prefixes.insert(
            "catalog".to_string(),
            "https://example.org/catalog/".to_string(),
        );
        schema
    }

    /// A tree-root container's multivalued scalar slot keeps its values:
    /// they land on the root record like any record's, so they render and
    /// the validator sees them — a list is neither a collection of records
    /// nor a single metadata scalar, and must not fall between the two.
    #[test]
    fn a_container_multivalued_scalar_slot_keeps_its_values() {
        let mut schema = SchemaDefinition::new("s");
        let mut root = ClassDefinition::new("Root");
        root.tree_root = true;
        let mut id = SlotDefinition::new("id");
        id.identifier = true;
        root.attributes.insert("id".to_string(), id);
        let mut keywords = SlotDefinition::new("keywords");
        keywords.multivalued = Some(true);
        keywords.range = Some("string".to_string());
        root.attributes.insert("keywords".to_string(), keywords);
        schema.classes.insert("Root".to_string(), root);

        let data: serde_norway::Value =
            serde_norway::from_str("id: r1\nkeywords: [alpha, beta]\n").unwrap();
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let root_inst = set
            .instances
            .iter()
            .find(|i| i.id == "r1")
            .expect("the identified root emits as a record");
        let keyword_values: Vec<String> = root_inst
            .slot_values
            .iter()
            .find(|sv| sv.slot == "keywords")
            .map(|sv| {
                sv.values
                    .iter()
                    .filter_map(|v| match v {
                        InstanceValue::Scalar(ScalarValue::String(s)) => Some(s.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            keyword_values,
            vec!["alpha".to_string(), "beta".to_string()],
            "both list values must survive ingestion"
        );
    }

    #[test]
    fn a_mixed_list_at_a_scalar_container_slot_keeps_every_element() {
        let mut schema = SchemaDefinition::new("s");
        let mut root = ClassDefinition::new("Root");
        root.tree_root = true;
        let mut id = SlotDefinition::new("id");
        id.identifier = true;
        root.attributes.insert("id".to_string(), id);
        let mut keywords = SlotDefinition::new("keywords");
        keywords.multivalued = Some(true);
        keywords.range = Some("string".to_string());
        root.attributes.insert("keywords".to_string(), keywords);
        schema.classes.insert("Root".to_string(), root);

        let data: serde_norway::Value =
            serde_norway::from_str("id: r1\nkeywords: [alpha, {stray: 1}]\n").unwrap();
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let root_inst = set
            .instances
            .iter()
            .find(|i| i.id == "r1")
            .expect("the identified root emits as a record");
        let keywords: Vec<&InstanceValue> = root_inst
            .slot_values
            .iter()
            .filter(|sv| sv.slot == "keywords")
            .flat_map(|sv| &sv.values)
            .collect();
        assert_eq!(
            keywords,
            vec![
                &InstanceValue::Scalar(ScalarValue::String("alpha".to_string())),
                &InstanceValue::Unexpected(ValueShape::Object),
            ]
        );
    }

    #[test]
    fn a_simple_dict_collection_reads_as_records_not_silence() {
        // LinkML's compact form: when a class has exactly one slot beyond its
        // key, a dict entry may map the key straight to that value —
        // `prefixes: {dcterms: http://…}` is the canonical example. This was
        // silently dropped before: a conforming file lost its records.
        let mut schema = SchemaDefinition::new("estate");
        schema.default_range = Some("string".to_string());
        let mut root = ClassDefinition::new("Root");
        root.tree_root = true;
        let mut providers = SlotDefinition::new("providers");
        providers.range = Some("Provider".to_string());
        providers.multivalued = Some(true);
        root.attributes.insert("providers".to_string(), providers);
        schema.classes.insert("Root".to_string(), root);
        let mut provider = ClassDefinition::new("Provider");
        let mut key = SlotDefinition::new("id");
        key.key = true;
        provider.attributes.insert("id".to_string(), key);
        provider
            .attributes
            .insert("name".to_string(), SlotDefinition::new("name"));
        schema.classes.insert("Provider".to_string(), provider);

        let data: serde_norway::Value =
            serde_norway::from_str("providers:\n  aws: Amazon Web Services\n  gcp: Google Cloud\n")
                .unwrap();
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            set.instances.len(),
            2,
            "both compact entries become records; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        let aws = set.instances.iter().find(|i| i.id == "aws").expect("aws");
        assert_eq!(
            aws.label, "Amazon Web Services",
            "the mapped value lands in the class's one non-key slot — here \
             `name`, which supplies the display label"
        );
        assert!(
            aws.slot_values.iter().any(|sv| sv.slot == "name"
                && sv.values.iter().any(|v| matches!(
                    v,
                    InstanceValue::Scalar(ScalarValue::String(s)) if s == "Amazon Web Services"
                ))),
            "and the authored assignment carries it; got: {:?}",
            aws.slot_values
        );
    }

    #[test]
    fn a_scalar_dict_entry_against_a_wider_class_is_not_guessed_into_a_record() {
        // The compact form is only defined for exactly-one-extra-slot
        // classes. With two, there is no fact about which slot the scalar
        // fills, so nothing is invented.
        let mut schema = SchemaDefinition::new("estate");
        schema.default_range = Some("string".to_string());
        let mut root = ClassDefinition::new("Root");
        root.tree_root = true;
        let mut providers = SlotDefinition::new("providers");
        providers.range = Some("Provider".to_string());
        providers.multivalued = Some(true);
        root.attributes.insert("providers".to_string(), providers);
        schema.classes.insert("Root".to_string(), root);
        let mut provider = ClassDefinition::new("Provider");
        let mut key = SlotDefinition::new("id");
        key.key = true;
        provider.attributes.insert("id".to_string(), key);
        provider
            .attributes
            .insert("name".to_string(), SlotDefinition::new("name"));
        provider
            .attributes
            .insert("region".to_string(), SlotDefinition::new("region"));
        schema.classes.insert("Provider".to_string(), provider);

        let data: serde_norway::Value =
            serde_norway::from_str("providers:\n  aws: Amazon Web Services\n").unwrap();
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.instances.is_empty(),
            "an ambiguous compact entry builds nothing; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
    }

    #[test]
    fn key_records_scope_per_dataset_while_identifier_records_stay_global() {
        // The LinkML split: `key` is unique within its container, so two
        // estates' same-keyed deployments are two individuals; `identifier`
        // is unique everywhere, so an identifier-carrying record is the same
        // individual whichever dataset states facts about it.
        let mut schema = SchemaDefinition::new("estate");
        schema.id = Some("https://example.org/estate".to_string());
        schema.default_prefix = Some("estate".to_string());
        schema.prefixes.insert(
            "estate".to_string(),
            "https://example.org/estate/".to_string(),
        );
        schema.default_range = Some("string".to_string());

        let mut root = ClassDefinition::new("Enterprise");
        root.tree_root = true;
        let mut root_id = SlotDefinition::new("id");
        root_id.identifier = true;
        root.attributes.insert("id".to_string(), root_id);
        for (slot_name, range) in [("deployments", "Deployment"), ("providers", "Provider")] {
            let mut slot = SlotDefinition::new(slot_name);
            slot.range = Some(range.to_string());
            slot.multivalued = Some(true);
            root.attributes.insert(slot_name.to_string(), slot);
        }
        schema.classes.insert("Enterprise".to_string(), root);

        // Deployment identifies by key (container-scoped); Provider by
        // identifier (global).
        let mut dep = ClassDefinition::new("Deployment");
        let mut key = SlotDefinition::new("id");
        key.key = true;
        dep.attributes.insert("id".to_string(), key);
        schema.classes.insert("Deployment".to_string(), dep);
        let mut provider = ClassDefinition::new("Provider");
        let mut ident = SlotDefinition::new("id");
        ident.identifier = true;
        provider.attributes.insert("id".to_string(), ident);
        // A plain slot alongside the identifier does not make the class
        // scope: only records a `key` names do.
        provider
            .attributes
            .insert("name".to_string(), SlotDefinition::new("name"));
        // Nor does a key beside the identifier: the identifier names the
        // records, so they stay global.
        let mut code = SlotDefinition::new("code");
        code.key = true;
        provider.attributes.insert("code".to_string(), code);
        schema.classes.insert("Provider".to_string(), provider);
        let read = |yaml: &str| {
            let data: serde_norway::Value = serde_norway::from_str(yaml).unwrap();
            InstanceSet::from_linkml_data(&schema, &data)
        };
        let acme = read("id: acme\ndeployments:\n  - id: api-gateway\nproviders:\n  - id: aws\n");
        let contoso =
            read("id: contoso\ndeployments:\n  - id: api-gateway\nproviders:\n  - id: aws\n");
        let iri_of = |set: &InstanceSet, id: &str| {
            let inst = set.instances.iter().find(|i| i.id == id).expect("record");
            instance_iri_string(&schema, inst)
        };
        assert_ne!(
            iri_of(&acme, "api-gateway"),
            iri_of(&contoso, "api-gateway"),
            "key-identified records are unique per container, so they scope"
        );
        assert_eq!(
            iri_of(&acme, "aws"),
            iri_of(&contoso, "aws"),
            "identifier-identified records are globally unique, so they merge"
        );
        assert_eq!(
            iri_of(&acme, "aws").as_deref(),
            Some("https://example.org/estate/aws"),
            "and the global record mints in the schema namespace, unscoped"
        );
    }

    #[test]
    fn records_of_an_identified_root_mint_under_that_root() {
        // acme's api-gateway and contoso's are different services that happen
        // to share a local name. Distinct entities need distinct IRIs.
        let schema = two_root_schema_with_catalog_prefix();
        let acme = two_root_set("id: acme\ndeployments:\n  - id: api-gateway\n");
        let contoso = two_root_set("id: contoso\ndeployments:\n  - id: api-gateway\n");
        let iri_of = |set: &InstanceSet| {
            let inst = set
                .instances
                .iter()
                .find(|i| i.id == "api-gateway")
                .expect("the deployment");
            instance_iri_string(&schema, inst)
        };
        assert_eq!(
            iri_of(&acme).as_deref(),
            Some("https://example.org/estate/acme/api-gateway")
        );
        assert_eq!(
            iri_of(&contoso).as_deref(),
            Some("https://example.org/estate/contoso/api-gateway")
        );
        assert_ne!(
            iri_of(&acme),
            iri_of(&contoso),
            "two estates' same-named services must not be one individual"
        );
    }

    #[test]
    fn a_record_named_by_an_absolute_iri_escapes_its_dataset_scope() {
        // A record grounded in an external standard — a DOI, an ORCID, a
        // FoodOn or ChEBI term — already denotes one thing worldwide. Nesting
        // it under the dataset that mentions it would mint a private copy and
        // break exactly the cross-schema co-reference those standards exist
        // for.
        let schema = two_root_schema_with_catalog_prefix();
        for authored in [
            "https://doi.org/10.1000/xyz",
            "urn:uuid:8f1a0e2c-0000-4000-8000-000000000000",
        ] {
            let set = two_root_set(&format!("id: acme\ndeployments:\n  - id: '{authored}'\n"));
            let inst = set
                .instances
                .iter()
                .find(|i| i.id == authored)
                .unwrap_or_else(|| panic!("the record named {authored}"));
            assert_eq!(
                instance_iri_string(&schema, inst).as_deref(),
                Some(authored),
                "an externally-grounded id is used as authored, not scoped \
                 beneath the dataset that mentions it"
            );
        }
    }

    #[test]
    fn the_root_itself_stays_the_anchor_rather_than_nesting_under_its_own_scope() {
        let schema = two_root_schema_with_catalog_prefix();
        let acme = two_root_set("id: acme\ndeployments:\n  - id: api-gateway\n");
        let root = acme
            .instances
            .iter()
            .find(|i| i.id == "acme")
            .expect("the root record");
        assert_eq!(
            instance_iri_string(&schema, root).as_deref(),
            Some("https://example.org/estate/acme"),
            "the root IS the scope, so it does not nest inside itself"
        );
    }

    #[test]
    fn two_datasets_sharing_a_root_id_keep_denoting_the_same_individuals() {
        // A teaching preview that subsets a worked example shares records on
        // purpose. Same root id, same scope, no opt-out needed.
        let schema = two_root_schema_with_catalog_prefix();
        let preview = two_root_set("id: acme\ndeployments:\n  - id: api-gateway\n");
        let full = two_root_set("id: acme\ndeployments:\n  - id: api-gateway\n  - id: billing\n");
        let iri_of = |set: &InstanceSet, id: &str| {
            let inst = set.instances.iter().find(|i| i.id == id).expect("record");
            instance_iri_string(&schema, inst)
        };
        assert_eq!(
            iri_of(&preview, "api-gateway"),
            iri_of(&full, "api-gateway"),
            "the shared record stays one individual across the pair"
        );
    }

    const VESSEL_DEPOT: &str = "\
name: Estate
default_range: string
classes:
  Depot:
    tree_root: true
    attributes:
      title: {}
      shelves: {range: Shelf, multivalued: true, inlined_as_list: true}
      pick: {inlined: true, any_of: [{range: Shelf}, {range: Crate}]}
      either: {any_of: [{range: Shelf}, {range: Crate}, {range: integer}]}
      cite: {any_of: [{range: Shelf}, {range: Crate}]}
      featured: {range: Shelf}
  Shelf:
    attributes:
      id: {identifier: true}
  Crate:
    attributes:
      id: {identifier: true}
      weight: {range: integer}
";

    #[test]
    fn an_id_at_a_slot_declaring_inlining_is_an_unusable_entry_that_says_why() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "name: Estate\ndefault_range: string\nclasses:\n  Depot:\n    tree_root: true\n    \
             attributes:\n      shelves: {range: Shelf, multivalued: true, inlined_as_list: true}\n      \
             crates: {range: Crate, multivalued: true, inlined_as_list: true}\n      \
             pick: {inlined: true, any_of: [{range: Shelf}, {range: Crate}]}\n  Shelf:\n    \
             attributes:\n      id: {identifier: true}\n  Crate:\n    attributes:\n      \
             id: {identifier: true}\n      shelf: {range: Shelf, inlined: true}\n",
        )
        .expect("schema");
        let set = InstanceSet::from_linkml_data(
            &schema,
            &serde_norway::from_str(
                "shelves:\n  - id: s1\npick: s1\ncrates:\n  - {id: c1, shelf: s1}\n",
            )
            .expect("data"),
        );
        let refused = |id: &str, slot: &str| {
            set.instances
                .iter()
                .chain(set.vessel.as_ref())
                .find(|i| i.id == id)
                .map(|i| i.values_at(slot).cloned().collect::<Vec<_>>())
        };
        assert_eq!(
            (refused(DATASET, "pick"), refused("c1", "shelf")),
            (
                Some(vec![InstanceValue::Unexpected(ValueShape::UnusableEntry)]),
                Some(vec![InstanceValue::Unexpected(ValueShape::UnusableEntry)])
            ),
            "an id at a slot declaring inlining is no record, on the container and on a record"
        );
        let reason = inline_only_reason(&serde_norway::Value::String("s1".into()));
        let mut entries = set
            .unusable_collection_entries
            .iter()
            .map(|u| (u.record.as_deref(), u.slot.as_str(), u.reason.as_str()))
            .collect::<Vec<_>>();
        entries.sort();
        assert_eq!(
            entries,
            vec![
                (None, "pick", reason.as_str()),
                (Some("c1"), "shelf", reason.as_str())
            ],
            "each refused id is an unusable entry naming where it sits and why"
        );
    }

    #[test]
    fn a_container_with_no_identifier_is_read_as_a_record_nothing_emits() {
        let schema: SchemaDefinition = serde_norway::from_str(VESSEL_DEPOT).expect("schema");
        let read = |yaml: &str| {
            InstanceSet::from_linkml_data(&schema, &serde_norway::from_str(yaml).expect("data"))
        };
        let set = read("title: T\nshelves:\n  - id: s1\ncite: s1\neither: 42\n");
        let vessel = set
            .vessel
            .as_ref()
            .expect("the container's fields are read");
        assert_eq!(
            (vessel.id.as_str(), vessel.types.as_slice()),
            (DATASET, ["Depot".to_string()].as_slice()),
            "the container is read as a record of its class, named for the dataset"
        );
        let values = |slot: &str| vessel.values_at(slot).cloned().collect::<Vec<_>>();
        assert_eq!(
            values("title"),
            vec![InstanceValue::Scalar(ScalarValue::String("T".into()))]
        );
        assert_eq!(
            values("shelves"),
            vec![InstanceValue::Reference {
                target: "s1".into(),
                held: true,
                written: ValueShape::Object,
            }],
            "a collection's record is held by the container"
        );
        assert_eq!(
            values("cite"),
            vec![InstanceValue::Reference {
                target: "s1".into(),
                held: false,
                written: ValueShape::String,
            }],
            "an id at a union of classes declaring references cites its record"
        );
        assert_eq!(
            values("either"),
            vec![InstanceValue::Scalar(ScalarValue::Integer(42))],
            "a number at a union that also allows integers is a literal"
        );
        assert_eq!(
            set.checked_records()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            vec![DATASET, "s1"],
            "the container is checked first and not emitted"
        );
        assert_eq!(
            set.instances
                .iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            vec!["s1"],
            "the container is not emitted"
        );

        let set = read("pick: {id: c1, weight: 2}\n");
        assert_eq!(
            set.vessel
                .as_ref()
                .map(|v| v.values_at("pick").cloned().collect::<Vec<_>>()),
            Some(vec![InstanceValue::Reference {
                target: "c1".into(),
                held: true,
                written: ValueShape::Object,
            }]),
            "a record at a union of classes is held by the container"
        );
        assert!(
            set.instances.iter().any(|i| i.id == "c1"),
            "the record is built; got: {:?}",
            set.instances
        );

        let set = read("shelves:\n  - id: 7\nfeatured: 7\n");
        assert_eq!(
            set.vessel
                .as_ref()
                .map(|v| v.values_at("featured").cloned().collect::<Vec<_>>()),
            Some(vec![InstanceValue::Unexpected(ValueShape::Number)]),
            "a number cites no record whose identifier is a string, as LinkML reads it \
             (`conformance/probe_vessel_fields.py`)"
        );

        let set = read("shelves: {s1: {}, s2: {id: zz}}\n");
        assert_eq!(
            set.vessel
                .as_ref()
                .map(|v| v.values_at("shelves").cloned().collect::<Vec<_>>()),
            Some(vec![
                InstanceValue::Unexpected(ValueShape::UnusableEntry),
                InstanceValue::Reference {
                    target: "s1".into(),
                    held: true,
                    written: ValueShape::Object,
                }
            ]),
            "a dict of two entries is two values of its collection: the one built and the \
             one refused"
        );

        let set = read("either: {weight: 2}\n");
        assert_eq!(
            set.instances
                .iter()
                .map(|i| (i.id.as_str(), i.types.as_slice()))
                .collect::<Vec<_>>(),
            vec![("either", ["Crate".to_string()].as_slice())],
            "a record in the container's own fields is named as under any container slot"
        );
    }

    #[test]
    fn a_container_that_is_no_record_is_named_root_whatever_key_it_sets() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "name: Estate\ndefault_range: string\nclasses:\n  Depot:\n    tree_root: true\n    \
             attributes:\n      name: {key: true}\n",
        )
        .expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("name: acme\nextra: 1\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(set.vessel.as_ref().map(|v| v.id.as_str()), Some(DATASET));
        assert_eq!(
            set.undeclared_fields
                .iter()
                .map(|u| (u.record.as_str(), u.field.as_str()))
                .collect::<Vec<_>>(),
            vec![(DATASET, "extra")]
        );
    }

    #[test]
    fn a_container_is_a_record_only_when_it_sets_its_identifier() {
        let schema: SchemaDefinition = serde_norway::from_str(
            &VESSEL_DEPOT.replace("      title:", "      id: {identifier: true}\n      title:"),
        )
        .expect("schema");
        let read = |yaml: &str| {
            InstanceSet::from_linkml_data(&schema, &serde_norway::from_str(yaml).expect("data"))
        };
        assert_eq!(
            read("id: d1\ntitle: T\n").vessel,
            None,
            "a container with an id is a record"
        );
        assert_eq!(
            read("title: T\n")
                .vessel
                .map(|v| v.values_at("title").cloned().collect::<Vec<_>>()),
            Some(vec![InstanceValue::Scalar(ScalarValue::String("T".into()))]),
            "a container that leaves its id blank is no record, and its fields are read"
        );
    }

    #[test]
    fn a_record_inlining_a_stub_of_itself_keeps_its_own_fields() {
        // The cases of `conformance/probe_inlined_self.py`: LinkML reads a
        // stub or a restatement of the holder as the one record.
        let schema: SchemaDefinition = serde_norway::from_str(SELF_INLINING).expect("schema");
        for sender in ["{id: p1}", "{id: p1, label: Outer}"] {
            let record = format!("{{id: p1, label: Outer, sender: {sender}}}");
            let in_a_dataset = InstanceSet::from_linkml_data(
                &schema,
                &serde_norway::from_str(&format!("parcels:\n  - {record}\n")).expect("data"),
            );
            let alone = InstanceSet::from_record(
                &schema,
                "Parcel",
                &serde_norway::from_str(&record).expect("record"),
            );
            for (how, set) in [("in a dataset", in_a_dataset), ("alone", alone)] {
                let p1: Vec<_> = set.instances.iter().filter(|i| i.id == "p1").collect();
                assert_eq!(
                    (
                        p1.len(),
                        p1.first().map(|i| i.label.as_str()),
                        p1.first()
                            .map(|i| i.values_at("sender").cloned().collect::<Vec<_>>()),
                        set.duplicate_ids.clone()
                    ),
                    (
                        1,
                        Some("Outer"),
                        Some(vec![InstanceValue::Reference {
                            target: "p1".into(),
                            held: false,
                            written: ValueShape::Object,
                        }]),
                        Vec::<String>::new()
                    ),
                    "sender: {sender} {how}: one p1 with its own label, citing itself; got: {:?}",
                    set.instances
                );
            }
        }
    }

    const SELF_INLINING: &str = "\
name: t
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      parcels: {range: Parcel, multivalued: true, inlined_as_list: true}
      sections: {range: Section, multivalued: true, inlined_as_list: true}
  Parcel:
    attributes:
      id: {identifier: true}
      label: {}
      sender: {range: Parcel, inlined: true}
      box: {range: Crate, inlined: true}
  Crate:
    attributes:
      id: {identifier: true}
  Section:
    attributes:
      name: {key: true}
      subsections: {range: Section, multivalued: true, inlined_as_list: true}
";

    fn self_inlining(yaml: &str) -> InstanceSet {
        let schema: SchemaDefinition = serde_norway::from_str(SELF_INLINING).expect("schema");
        InstanceSet::from_linkml_data(&schema, &serde_norway::from_str(yaml).expect("data"))
    }

    #[test]
    fn a_copy_contradicting_its_holder_is_reported_and_what_it_holds_kept() {
        let set = self_inlining(
            "parcels:\n  - {id: p1, label: Outer, sender: {id: p1, label: Inner, sender: {id: p2}}}\n",
        );
        assert_eq!(
            (
                set.instances
                    .iter()
                    .find(|i| i.id == "p1")
                    .map(|i| i.label.as_str()),
                set.instances.iter().any(|i| i.id == "p2"),
                set.duplicate_ids
            ),
            (Some("Outer"), true, vec!["p1".to_string()]),
            "the holder is kept and the contradiction reported, and the copy's own record \
             stays, as LinkML keeps it (`conformance/probe_inlined_self.py`)"
        );
        let twice = self_inlining(
            "parcels:\n  - {id: p1, label: Outer, sender: {id: p1, label: Inner, sender: {id: p1, \
             label: Third}}}\n",
        );
        assert_eq!(
            twice.duplicate_ids,
            vec!["p1".to_string()],
            "two contradicting copies are reported, not cancelled out; got: {:?}",
            twice.instances
        );
    }

    #[test]
    fn a_copy_reached_through_another_record_is_its_holder() {
        let set = self_inlining(
            "parcels:\n  - {id: p1, label: Outer, sender: {id: p2, label: Mid, sender: {id: p1}}}\n",
        );
        let find = |id: &str| set.instances.iter().find(|i| i.id == id);
        assert_eq!(
            (
                find("p1").map(|i| i.label.as_str()),
                find("p2").map(|i| i.values_at("sender").cloned().collect::<Vec<_>>()),
                set.duplicate_ids.clone()
            ),
            (
                Some("Outer"),
                Some(vec![InstanceValue::Reference {
                    target: "p1".into(),
                    held: false,
                    written: ValueShape::Object,
                }]),
                vec![]
            ),
            "p2 cites p1, whose copy it holds, and p1 keeps its fields"
        );
        let contradicted = self_inlining(
            "parcels:\n  - {id: p1, label: Outer, sender: {id: p2, label: Mid, sender: {id: p1, \
             label: Inner}}}\n",
        );
        assert_eq!(
            contradicted.duplicate_ids,
            vec!["p1".to_string()],
            "the copy is checked against p1, not the record it sits in"
        );
    }

    #[test]
    fn a_copy_is_checked_where_it_sits_and_its_records_are_held_by_its_holder() {
        let set = self_inlining(
            "parcels:\n  - {id: p1, sender: {id: p1, box: {id: c1}}, box: {id: c1}}\n",
        );
        assert_eq!(
            (
                set.copies.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
                set.instances
                    .iter()
                    .find(|i| i.id == "p1")
                    .map(|i| i.values_at("box").cloned().collect::<Vec<_>>())
            ),
            (
                vec!["p1.sender"],
                Some(vec![InstanceValue::Reference {
                    target: "c1".into(),
                    held: true,
                    written: ValueShape::Object,
                }])
            ),
            "the copy is kept for checking under its place, and c1, built first inside the \
             copy, is held by p1"
        );

        let schema: SchemaDefinition = serde_norway::from_str(
            &SELF_INLINING.replace("      label: {}", "      label: {required: true}"),
        )
        .expect("schema");
        let stub = InstanceSet::from_linkml_data(
            &schema,
            &serde_norway::from_str("parcels:\n  - {id: p1, label: Outer, sender: {id: p1}}\n")
                .expect("data"),
        );
        assert_eq!(
            crate::validate::validate_instances(&schema, &stub)
                .iter()
                .map(|v| (v.record.as_str(), crate::findings::Finding::kind(v)))
                .collect::<Vec<_>>(),
            vec![("p1.sender", crate::findings::kind::REQUIRED_SLOT_ABSENT)],
            "LinkML refuses a stub leaving a required slot out, so verify reports it where it sits"
        );
    }

    #[test]
    fn a_copy_is_checked_against_the_record_kept_under_its_id() {
        let set = self_inlining(
            "parcels:\n  - {id: p1, label: A, sender: {id: p1}}\n  - {id: p9, sender: {id: p1, sender: \
             {id: p1, label: A}}}\n",
        );
        assert_eq!(
            set.duplicate_ids,
            Vec::<String>::new(),
            "the copy restates the first p1, which is kept, so nothing is lost"
        );
    }

    #[test]
    fn a_container_that_is_a_record_can_hold_a_copy_of_itself() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "\
name: t
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id: {identifier: true}
      label: {}
      roots: {range: Root, multivalued: true, inlined_as_list: true}
",
        )
        .expect("schema");
        let set = InstanceSet::from_linkml_data(
            &schema,
            &serde_norway::from_str("id: r1\nlabel: Top\nroots:\n  - {id: r1}\n").expect("data"),
        );
        assert_eq!(
            (
                set.root_record.as_deref(),
                set.instances
                    .iter()
                    .find(|i| i.id == "r1")
                    .map(|i| i.label.as_str()),
                set.duplicate_ids.clone(),
                set.root_collision.clone()
            ),
            (Some("r1"), Some("Top"), vec![], None),
            "the container keeps its fields and cites itself (`conformance/probe_inlined_self.py`)"
        );
    }

    #[test]
    fn only_a_same_class_record_under_its_holders_identifier_is_a_copy() {
        let ids = |set: &InstanceSet| {
            let mut ids: Vec<(String, String)> = set
                .instances
                .iter()
                .map(|i| (i.id.clone(), i.types.join(",")))
                .collect();
            ids.sort();
            ids
        };
        let keyed = self_inlining("sections:\n  - {name: a, subsections: [{name: a}]}\n");
        assert_eq!(
            keyed.duplicate_ids,
            vec!["a".to_string()],
            "a key is unique only within its container, so a child keyed alike is another \
             record, and the two collide; got: {:?}",
            ids(&keyed)
        );
        let other_class = self_inlining("parcels:\n  - {id: p1, label: Outer, box: {id: p1}}\n");
        assert_eq!(
            other_class.duplicate_ids,
            vec!["p1".to_string()],
            "a record of another class under the same id is no copy; got: {:?}",
            ids(&other_class)
        );
        assert!(
            other_class
                .instances
                .iter()
                .any(|i| i.id == "p1" && i.types == ["Crate"]),
            "it is built, not read as the holder; got: {:?}",
            ids(&other_class)
        );
        let root_named = self_inlining("parcels:\n  - {id: '(root)', label: X}\n");
        assert!(
            root_named.instances.iter().any(|i| i.id == "(root)"),
            "a record whose id spells the container's name is still built; got: {:?}",
            ids(&root_named)
        );
        let unnamed_root: SchemaDefinition = serde_norway::from_str(
            "\
name: t
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id: {identifier: true}
      label: {}
      roots: {range: Root, multivalued: true, inlined_as_list: true}
",
        )
        .expect("schema");
        let placed = self_inlining(
            "parcels:\n  - {id: a.sender, label: G, sender: {id: a, sender: {label: G}}}\n",
        );
        assert!(
            placed.copies.is_empty(),
            "a record named by its place is no copy, whatever its place spells; got: {:?}",
            placed.copies
        );
        let held = InstanceSet::from_linkml_data(
            &unnamed_root,
            &serde_norway::from_str("roots:\n  - {id: '(root)', label: X}\n").expect("data"),
        );
        assert!(
            held.instances.iter().any(|i| i.id == "(root)"),
            "a container that leaves its id out is no holder to copy; got: {:?}",
            ids(&held)
        );
    }

    #[test]
    fn records_of_a_vessel_root_mint_exactly_as_before() {
        // Scoping is off by default: a root with no identifier is not a
        // scope-bearing entity, so nothing about its records changes.
        let mut schema: SchemaDefinition =
            serde_norway::from_str(XREF_SCHEMA).expect("parse xref schema");
        schema.default_prefix = Some("estate".to_string());
        schema.prefixes.insert(
            "estate".to_string(),
            "https://example.org/estate/".to_string(),
        );
        let set = xref_set("providers:\n  - id: aws\n");
        let aws = set.instances.iter().find(|i| i.id == "aws").expect("aws");
        assert_eq!(
            instance_iri_string(&schema, aws).as_deref(),
            Some("https://example.org/estate/aws"),
            "a vessel root introduces no scope segment"
        );
    }

    #[test]
    fn a_shared_record_authored_by_curie_mints_where_other_datasets_point() {
        // The reference/scoped refactor's join: a catalogue record named by
        // CURIE emits the very IRI a scoped dataset's `catalog:aws` resolves
        // to. LinkML's own rule — a CURIE identifier expands against the
        // schema's prefixes — is what makes this work with no scoping.
        let catalog = two_root_set("id: catalog:main\nproviders:\n  - id: catalog:aws\n");
        let schema = two_root_schema_with_catalog_prefix();
        let aws = catalog
            .instances
            .iter()
            .find(|i| i.id == "catalog:aws")
            .expect("the catalogue's provider");
        assert_eq!(
            instance_iri_string(&schema, aws).as_deref(),
            Some("https://example.org/catalog/aws"),
            "a CURIE-named shared record mints into the shared namespace"
        );
    }

    #[test]
    fn the_same_record_authored_bare_mints_elsewhere_and_does_not_join() {
        // The silent half of the same contract: authored bare, the record
        // lands in the schema's namespace, so a `catalog:aws` reference
        // resolves to nothing this dataset produced — both halves valid,
        // nothing joined. Documented because the failure is invisible.
        let catalog = two_root_set("id: aws-catalog\nproviders:\n  - id: aws\n");
        let schema = two_root_schema_with_catalog_prefix();
        let aws = catalog
            .instances
            .iter()
            .find(|i| i.id == "aws")
            .expect("the catalogue's provider");
        assert_eq!(
            instance_iri_string(&schema, aws).as_deref(),
            Some("https://example.org/estate/aws-catalog/aws"),
            "a bare id scopes under its own dataset's root, NOT into the \
             shared namespace — so `catalog:aws` does not resolve to it"
        );
    }

    #[test]
    fn a_file_matching_no_root_names_the_candidates_instead_of_guessing() {
        let orphan = two_root_set("widgets:\n  - id: w1\n");
        assert!(
            orphan.instances.is_empty(),
            "nothing is invented from a file that conforms to no root"
        );
        let ambiguity = orphan
            .root_candidates
            .as_ref()
            .expect("an unmatched file records the candidates it could not choose between");
        assert!(
            ambiguity.contains(&"Enterprise".to_string())
                && ambiguity.contains(&"ProviderCatalog".to_string()),
            "both roots are named so the author can see the choice; got: {ambiguity:?}"
        );
        assert!(
            orphan.root.is_none(),
            "and no root is claimed when none was chosen"
        );
    }

    #[test]
    fn a_file_matching_two_roots_equally_is_reported_not_resolved_by_sort_order() {
        // `id` alone is a slot of both roots, so nothing distinguishes them.
        let tie = two_root_set("id: ambiguous\n");
        assert!(
            tie.root.is_none(),
            "a tie must not be broken silently; got: {:?}",
            tie.root
        );
        assert!(
            tie.root_candidates.is_some(),
            "the tie is reported for the author to resolve"
        );
    }

    #[test]
    fn a_single_root_schema_still_reads_a_file_with_keys_it_does_not_declare() {
        // Long-standing behaviour: unknown container keys are skipped, not
        // fatal. Adding selection must not turn that into an error.
        // No key the root declares at all: the sole root is still the root,
        // and the file simply reads as empty. Treating "nothing matched" as
        // ambiguity would make a one-root schema start erroring on data it
        // has always accepted.
        let barren = xref_set("unknown_key: 3\n");
        assert_eq!(
            barren.root.as_deref(),
            Some("Root"),
            "one root is chosen whatever the file holds; got: {:?}",
            barren.root
        );
        assert!(
            barren.root_candidates.is_none(),
            "and nothing is reported as ambiguous when there is one candidate"
        );

        let set = xref_set("providers:\n  - id: aws\nunknown_key: 3\n");
        assert!(
            set.root_candidates.is_none(),
            "one root leaves nothing to choose between"
        );
        assert_eq!(
            set.root.as_deref(),
            Some("Root"),
            "the sole root is still the root"
        );
        assert_eq!(
            set.instances.iter().filter(|i| i.id == "aws").count(),
            1,
            "and the records it does declare are still read"
        );
    }

    #[test]
    fn a_tree_root_that_declares_an_identifier_is_itself_a_record() {
        let data: serde_norway::Value = serde_norway::from_str(ROOT_DATA).expect("parse");
        let set = InstanceSet::from_linkml_data(&root_schema(true), &data);

        let root = set
            .instances
            .iter()
            .find(|i| i.id == "acme")
            .unwrap_or_else(|| {
                panic!(
                    "the root must emit as a record; got: {:?}",
                    set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
                )
            });
        assert_eq!(root.types, vec!["Enterprise".to_string()]);
        assert_eq!(root.label, "Acme Corp", "its label slot still applies");
        assert_eq!(
            set.instances.len(),
            3,
            "the root joins the records it contains, without duplicating them"
        );
    }

    #[test]
    fn the_root_references_the_records_it_contains() {
        // A collection slot on the root is a declared slot with a class
        // range like any other, so it draws edges under its own predicate.
        let data: serde_norway::Value = serde_norway::from_str(ROOT_DATA).expect("parse");
        let set = InstanceSet::from_linkml_data(&root_schema(true), &data);
        let root = set.instances.iter().find(|i| i.id == "acme").expect("root");
        let mut edges: Vec<(&str, &str)> = root
            .references
            .iter()
            .map(|r| (r.property.as_str(), r.target.as_str()))
            .collect();
        edges.sort_unstable();
        assert_eq!(
            edges,
            vec![("deployments", "d1"), ("deployments", "d2")],
            "each contained record is referenced under the slot that holds it"
        );
    }

    #[test]
    fn an_identified_roots_cross_graph_references_are_external() {
        // A benchmark-shaped dataset records IRIs into a graph that is by
        // definition someone else's: the root's own collection slots hold
        // absolute IRIs naming no record in this file. Those references are
        // outside the dataset exactly as a record slot's would be, so they
        // carry the same external marking — exempt from the dangling check
        // and named in the cross-graph summary.
        let data: serde_norway::Value = serde_norway::from_str(
            "id: acme\nname: Acme Corp\ndeployments:\n  - https://other.example/d1\n",
        )
        .expect("parse");
        let set = InstanceSet::from_linkml_data(&root_schema(true), &data);
        let root = set.instances.iter().find(|i| i.id == "acme").expect("root");
        let r = root.references.first().expect("a reference");
        assert!(
            r.external,
            "an absolute IRI on the root's own slot points outside this dataset; got: {r:?}"
        );
        assert!(
            set.external_references
                .iter()
                .any(|e| e.target == "https://other.example/d1" && e.referrer == "acme"),
            "and it is summarized rather than passing silently; got: {:?}",
            set.external_references
        );
    }

    #[test]
    fn an_identified_roots_bare_id_references_stay_dangling_checked() {
        // The external exemption must not swallow the typo case: a bare id
        // on the root's slot is a promise about *this* dataset, so it stays
        // non-external and the dangling check still owns it.
        let data: serde_norway::Value =
            serde_norway::from_str("id: acme\nname: Acme Corp\ndeployments:\n  - nope\n")
                .expect("parse");
        let set = InstanceSet::from_linkml_data(&root_schema(true), &data);
        let root = set.instances.iter().find(|i| i.id == "acme").expect("root");
        let r = root.references.first().expect("a reference");
        assert!(!r.external, "a bare id stays an intra-dataset reference");
        assert!(
            set.external_references.is_empty(),
            "and is not summarized as external; got: {:?}",
            set.external_references
        );
    }

    #[test]
    fn a_container_without_an_identifier_stays_unemitted() {
        // A pure vessel — wine's catalogue shape — must not start producing
        // a spurious node just because the root is now emittable.
        let data: serde_norway::Value = serde_norway::from_str(ROOT_DATA).expect("parse");
        let set = InstanceSet::from_linkml_data(&root_schema(false), &data);
        assert_eq!(
            set.instances.len(),
            2,
            "only the contained records; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(!set.instances.iter().any(|i| i.id == "acme"));
    }

    #[test]
    fn an_emitted_root_keeps_its_scalars_as_dataset_metadata() {
        // Emitting the record must not cost the metadata block its content.
        let data: serde_norway::Value = serde_norway::from_str(ROOT_DATA).expect("parse");
        let set = InstanceSet::from_linkml_data(&root_schema(true), &data);
        assert!(
            set.metadata
                .iter()
                .any(|(k, v)| k == "name" && v == "Acme Corp"),
            "got: {:?}",
            set.metadata
        );
    }

    #[test]
    fn un_narrowed_any_of_union_values_ingest_as_references() {
        let set = union_set(UNION_DATA);
        let a1 = find(&set, "a1");
        let mut targets: Vec<&str> = a1.references.iter().map(|r| r.target.as_str()).collect();
        targets.sort_unstable();
        assert_eq!(
            targets,
            vec!["d1", "q1"],
            "an any_of union of classes makes its values references, not literals"
        );
        let has_input = a1
            .slot_values
            .iter()
            .find(|sv| sv.slot == "hasInput")
            .expect("hasInput recorded");
        assert!(
            has_input
                .values
                .iter()
                .all(|v| matches!(v, InstanceValue::Reference { .. })),
            "got: {:?}",
            has_input.values
        );

        let s1 = find(&set, "s1");
        assert_eq!(
            s1.references
                .iter()
                .map(|r| (r.property.as_str(), r.target.as_str()))
                .collect::<Vec<_>>(),
            vec![("qualifies", "c1")],
            "a never-narrowed union slot references too"
        );
    }

    #[test]
    fn an_inlined_object_at_a_multi_class_union_is_reported_not_guessed() {
        // With several class members it is ambiguous which one an inlined
        // object instantiates, so the value is recorded as unusable rather
        // than silently built as one of them.
        let set = union_set("acts:\n  - {id: a1, hasInput: [{id: x1}]}\n");
        let a1 = find(&set, "a1");
        let has_input = a1
            .slot_values
            .iter()
            .find(|sv| sv.slot == "hasInput")
            .expect("hasInput recorded");
        assert!(
            matches!(has_input.values.as_slice(), [InstanceValue::Unexpected(_)]),
            "an ambiguous inlined object is recorded as unusable; got: {:?}",
            has_input.values
        );
        assert!(
            a1.references.is_empty(),
            "and draws no edge; got: {:?}",
            a1.references
        );
        assert!(
            !set.instances.iter().any(|i| i.id == "x1"),
            "nor is a record invented for it"
        );
    }

    /// Records authored inline at a slot that declares references are
    /// still built, and counted once per record and slot, in whichever
    /// spelling: list entries, an id-keyed dict, or a single mapping. A
    /// slot that declares inlining, one ranged on a class with no
    /// identifier, and a slot ranged on a key-only class are never counted.
    #[test]
    fn inline_records_at_a_reference_declared_slot_are_counted_per_slot() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "\
name: Library
default_range: string
classes:
  Library:
    tree_root: true
    attributes:
      books: {range: Book, multivalued: true}
      archived: {range: Book, multivalued: true}
      shelved: {range: Book, multivalued: true, inlined_as_list: true}
      stamps: {range: Stamp, multivalued: true}
  Book:
    attributes:
      id: {identifier: true}
      sequel: {range: Book}
      notes: {range: Note, multivalued: true}
  Note:
    attributes:
      text: {}
  Stamp:
    attributes:
      code: {key: true}
",
        )
        .unwrap();
        let data: serde_norway::Value = serde_norway::from_str(
            "\
books:
  - {id: b1, sequel: {id: b2}, notes: [{text: x}, {text: y}]}
  - {id: b3}
  - b4
archived:
  b5: {}
  b6: {}
shelved:
  - {id: b4}
stamps:
  - {code: s1}
",
        )
        .unwrap();

        let set = InstanceSet::from_linkml_data(&schema, &data);

        let found: Vec<(Option<&str>, &str, &[String], usize)> = set
            .undeclared_inlinings
            .iter()
            .map(|u| {
                (
                    u.record.as_deref(),
                    u.slot.as_str(),
                    u.ranges.as_slice(),
                    u.count,
                )
            })
            .collect();
        assert_eq!(
            found,
            vec![
                (None, "archived", &["Book".to_string()][..], 2),
                (None, "books", &["Book".to_string()][..], 2),
                (Some("b1"), "sequel", &["Book".to_string()][..], 1),
            ],
            "list entries and dict entries count per slot; b4 is a reference; \
             shelved declares inlining; notes and stamps range on classes that \
             are always inlined"
        );
        let ids: Vec<&str> = set.instances.iter().map(|i| i.id.as_str()).collect();
        for id in ["b1", "b2", "b3", "b4", "b5", "b6"] {
            assert!(
                ids.contains(&id),
                "the finding is a report, not a refusal: {id} loads"
            );
        }
    }

    #[test]
    fn an_inlined_object_at_a_single_class_range_is_built() {
        // The unambiguous counterpart: exactly one class member, so the
        // object is built and linked.
        let set = union_set("searches:\n  - {id: ls1, hasInput: [{id: q9}]}\n");
        assert_eq!(
            find(&set, "ls1")
                .references
                .iter()
                .map(|r| r.target.as_str())
                .collect::<Vec<_>>(),
            vec!["q9"],
            "a single class target makes the inlined object a record"
        );
        assert!(set.instances.iter().any(|i| i.id == "q9"), "and it exists");

        // Un-wrapped, the mapping is a dict-spelled collection whose key
        // names a field of the range — the same refusal and advice the
        // container gives, at any depth.
        let set = union_set("searches:\n  - {id: ls1, hasInput: {id: q9}}\n");
        assert!(
            !set.instances.iter().any(|i| i.id == "q9"),
            "no record builds from a field-named key"
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.slot == "hasInput"
                    && u.reason.contains("wrap records in a list")
                    && u.record.as_deref() == Some("ls1")),
            "the entry is reported with the fix, naming its holding record; got: {:?}",
            set.unusable_collection_entries
        );
    }

    #[test]
    fn slot_usage_any_of_narrowing_ingests_references() {
        let set = union_set(
            "\
searches:
  - {id: ls1, hasInput: [q1]}
extractions:
  - {id: ex1, hasInput: [d1]}
questions:
  - {id: q1}
docs:
  - {id: d1}
",
        );
        assert_eq!(
            find(&set, "ls1")
                .references
                .iter()
                .map(|r| r.target.as_str())
                .collect::<Vec<_>>(),
            vec!["q1"],
            "a slot_usage scalar narrowing still yields a reference"
        );
        assert_eq!(
            find(&set, "ex1")
                .references
                .iter()
                .map(|r| r.target.as_str())
                .collect::<Vec<_>>(),
            vec!["d1"],
            "a slot_usage any_of narrowing yields a reference"
        );
    }

    #[test]
    fn container_scalar_slots_become_dataset_metadata() {
        // A data file's top-level `title:`/`description:` describe the
        // dataset itself. They are not records, but they must not vanish —
        // they surface as the dataset's metadata.
        let schema = wine_schema();
        let data: serde_norway::Value = serde_norway::from_str(
            "title: Tasting catalog\ndescription: A curated cellar\nwines: []\nwineries: []\n",
        )
        .expect("parse data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            set.metadata,
            vec![
                ("title".to_string(), "Tasting catalog".to_string()),
                ("description".to_string(), "A curated cellar".to_string()),
            ],
            "container scalars, in the data file's order"
        );
    }

    #[test]
    fn an_undeclared_field_keeps_its_list() {
        let (_, set) = depot_set("parcels:\n  - {id: p1, bogus: [a, b]}\n");
        assert_eq!(
            find(&set, "p1").values_at("bogus").collect::<Vec<_>>(),
            vec![
                &InstanceValue::Scalar(ScalarValue::String("a".into())),
                &InstanceValue::Scalar(ScalarValue::String("b".into()))
            ],
            "no slot holds an undeclared field to one value or a list"
        );
    }

    #[test]
    fn a_container_value_of_the_wrong_list_shape_is_no_metadata() {
        let schema: SchemaDefinition = serde_norway::from_str(&VESSEL_DEPOT.replace(
            "      title: {}",
            "      title: {}\n      notes: {multivalued: true}\n      subtitle: {}",
        ))
        .expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("title: [T]\nnotes: north\nsubtitle: S\n").expect("data");
        assert_eq!(
            InstanceSet::from_linkml_data(&schema, &data).metadata,
            vec![("subtitle".to_string(), "S".to_string())],
            "a list where one value belongs and one value where a list belongs are shown nowhere"
        );
    }

    #[test]
    fn a_dataset_without_container_scalars_has_no_metadata() {
        let schema = wine_schema();
        let data: serde_norway::Value =
            serde_norway::from_str("wines: []\nwineries: []\n").expect("parse data");
        assert!(
            InstanceSet::from_linkml_data(&schema, &data)
                .metadata
                .is_empty()
        );
    }

    #[test]
    fn empty_when_the_data_has_no_container_records() {
        let schema = wine_schema();
        let data: serde_norway::Value =
            serde_norway::from_str("wines: []\nwineries: []\n").expect("parse data");
        assert!(InstanceSet::from_linkml_data(&schema, &data).is_empty());
    }

    #[test]
    fn from_linkml_data_reads_tree_root_container_records() {
        let schema = wine_schema();
        let data: serde_norway::Value = serde_norway::from_str(
            "\
wines:
  - id: chateauMorgon
    name: Château Morgon
    color: red
    produced_by: morgonEstate
wineries:
  - id: morgonEstate
    name: Morgon Estate
",
        )
        .expect("parse data");

        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(set.instances.len(), 2, "two records → two instances");

        // Deterministic id ordering, like the OWL path.
        assert_eq!(set.instances[0].id, "chateauMorgon");
        assert_eq!(set.instances[1].id, "morgonEstate");

        let wine = &set.instances[0];
        assert_eq!(wine.types, ["Wine"], "typed by its container slot's range");
        assert_eq!(wine.label, "Château Morgon", "the name slot is the label");
        // A class-ranged scalar value is a typed reference (an edge), by id.
        assert_eq!(wine.references.len(), 1);
        assert_eq!(wine.references[0].property, "produced_by");
        assert_eq!(wine.references[0].target, "morgonEstate");
        // A type-ranged value is a literal; the identifier and label slots are
        // not repeated as literals.
        assert_eq!(wine.literals, [("color".to_string(), "red".to_string())]);

        // The typed, slot-keyed validation view (ADR-008) records *every*
        // authored slot — including the id and name the display fields consume —
        // keyed by slot name and sorted, with the class-ranged value as a
        // reference rather than a scalar.
        assert_eq!(
            wine.slot_values,
            vec![
                SlotValue {
                    slot: "color".to_string(),
                    values: vec![InstanceValue::Scalar(ScalarValue::String(
                        "red".to_string()
                    ))],
                },
                SlotValue {
                    slot: "id".to_string(),
                    values: vec![InstanceValue::Scalar(ScalarValue::String(
                        "chateauMorgon".to_string()
                    ))],
                },
                SlotValue {
                    slot: "name".to_string(),
                    values: vec![InstanceValue::Scalar(ScalarValue::String(
                        "Château Morgon".to_string()
                    ))],
                },
                SlotValue {
                    slot: "produced_by".to_string(),
                    values: vec![InstanceValue::Reference {
                        target: "morgonEstate".to_string(),
                        held: false,
                        written: ValueShape::String,
                    }],
                },
            ]
        );

        let winery = &set.instances[1];
        assert_eq!(winery.types, ["Winery"]);
        assert_eq!(winery.label, "Morgon Estate");
        assert!(winery.references.is_empty());
    }

    #[test]
    fn from_linkml_data_reads_container_collection_spellings() {
        let schema = wine_schema();
        // wineries as an identifier-keyed mapping (CompactDict), not a list.
        let data: serde_norway::Value = serde_norway::from_str(
            "\
wineries:
  morgonEstate:
    name: Morgon Estate
",
        )
        .expect("parse data");

        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(set.instances.len(), 1);
        assert_eq!(set.instances[0].id, "morgonEstate", "the map key is the id");
        assert_eq!(set.instances[0].label, "Morgon Estate");
        // The identifier supplied as the map key is recorded in slot_values, so
        // a validator sees the identifier slot present (ADR-008).
        assert_eq!(
            set.instances[0].slot_values,
            vec![
                SlotValue {
                    slot: "id".to_string(),
                    values: vec![InstanceValue::Scalar(ScalarValue::String(
                        "morgonEstate".to_string()
                    ))],
                },
                SlotValue {
                    slot: "name".to_string(),
                    values: vec![InstanceValue::Scalar(ScalarValue::String(
                        "Morgon Estate".to_string()
                    ))],
                },
            ]
        );

        // The dict spelling wrapped in a stray list is a reported arity
        // mistake, never one phantom record named after nothing: a list
        // element whose keys name no field and whose values are all
        // nested reads as an id-keyed dict.
        let data: serde_norway::Value = serde_norway::from_str(
            "\
wineries:
  - morgonEstate:
      name: Morgon Estate
    chateauNord:
      name: Chateau Nord
",
        )
        .expect("parse data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.instances.is_empty(),
            "no record builds from the wrapped dict; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.slot == "wineries" && u.reason.contains("its own entry")),
            "the entry is reported with the fix; got: {:?}",
            set.unusable_collection_entries
        );

        // One entry is one record: a single unknown object-valued field is
        // a typo'd or extension field on a record, kept and named — never
        // read as a one-record dict collection.
        let data: serde_norway::Value =
            serde_norway::from_str("wineries:\n  - provenance:\n      source: registry\n")
                .expect("parse data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            set.instances.len(),
            1,
            "the typo record builds; got: {:?}",
            set.unusable_collection_entries
        );
        assert!(
            set.undeclared_fields
                .iter()
                .any(|u| u.field == "provenance"),
            "and the offending key is named; got: {:?}",
            set.undeclared_fields
        );
        assert!(set.unusable_collection_entries.is_empty());

        // Unquoted keys name no field either: a wrapped dict keyed by
        // numbers is the same mistake as one keyed by strings.
        let data: serde_norway::Value = serde_norway::from_str(
            "wineries:\n  - 1990:\n      name: Morgon\n    1991:\n      name: Nord\n",
        )
        .expect("parse data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.instances.is_empty() && !set.unusable_collection_entries.is_empty(),
            "number-keyed wrapped dicts are refused too; got: {:?} / {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>(),
            set.unusable_collection_entries
        );

        // A mixed dict — one record entry beside a null — still reads as
        // a dict, not as one record with two odd fields.
        let data: serde_norway::Value =
            serde_norway::from_str("wineries:\n  - morgon:\n      name: Morgon\n    nord: null\n")
                .expect("parse data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.instances.is_empty() && !set.unusable_collection_entries.is_empty(),
            "mixed wrapped dicts are refused; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );

        // A dict entry whose value is itself an id-keyed dict is the same
        // mistake one level down: no record materializes under the outer
        // key, and the entry is reported by it.
        let data: serde_norway::Value =
            serde_norway::from_str("wineries:\n  group1:\n    w1: {name: A}\n    w2: {name: B}\n")
                .expect("parse data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "group1"),
            "no record is minted from the grouping key; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.key.as_deref() == Some("group1")),
            "the entry is reported by its key; got: {:?}",
            set.unusable_collection_entries
        );

        // A bare scalar is neither spelling, and LinkML refuses it as not a
        // list: it loads nothing and keeps that shape on the container, as
        // on a record. A null is an absent slot.
        for scalar in ["7", "true", "morgonEstate"] {
            let data: serde_norway::Value =
                serde_norway::from_str(&format!("wineries: {scalar}\n")).expect("parse data");
            let set = InstanceSet::from_linkml_data(&schema, &data);
            assert_eq!(
                (
                    set.instances.len(),
                    set.vessel
                        .as_ref()
                        .map(|v| v.values_at("wineries").cloned().collect::<Vec<_>>()),
                    set.unusable_collection_entries.len()
                ),
                (
                    0,
                    Some(vec![InstanceValue::Unexpected(ValueShape::NotAList)]),
                    0
                ),
                "`wineries: {scalar}` builds nothing and is one value where a list belongs"
            );
        }
        let data: serde_norway::Value = serde_norway::from_str("wineries:\n").expect("parse data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            set.unusable_collection_entries,
            Vec::new(),
            "a null collection is an absent slot"
        );

        // The dict spellings survive below the container too: a record's
        // own multivalued slots read them the same way, at a single class
        // and at a union of classes.
        const NESTED_DICT_SCHEMA: &str = "\
name: Estate
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      buildings:
        range: Building
        multivalued: true
  Building:
    attributes:
      id:
        identifier: true
      rooms:
        range: Room
        multivalued: true
      bins:
        range: Room
        maximum_cardinality: 3
      prime:
        range: Room
        multivalued: true
        maximum_cardinality: 1
      fixtures:
        multivalued: true
        any_of:
          - range: Lamp
          - range: Sink
  Room:
    attributes:
      id:
        identifier: true
      area:
        range: integer
  Lamp:
    attributes:
      id:
        identifier: true
      lumen:
        range: integer
  Sink:
    attributes:
      id:
        identifier: true
      basin:
        range: string
";
        let schema: SchemaDefinition = serde_norway::from_str(NESTED_DICT_SCHEMA).expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "\
id: est
buildings:
  - id: b1
    rooms:
      r1: {area: 9}
      r2: 12
    fixtures:
      f1: {lumen: 800}
      f2: {basin: steel}
",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let ids: Vec<&str> = set.instances.iter().map(|i| i.id.as_str()).collect();
        for (id, class) in [
            ("r1", "Room"),
            ("r2", "Room"),
            ("f1", "Lamp"),
            ("f2", "Sink"),
        ] {
            let entry = set
                .instances
                .iter()
                .find(|i| i.id == id)
                .unwrap_or_else(|| panic!("{id} loads from the nested dict; got: {ids:?}"));
            assert_eq!(entry.types, vec![class], "{id} builds as its own member");
        }
        assert!(
            !set.instances.iter().any(|i| i.id.starts_with("Room-")),
            "no phantom record is minted from the dict itself; got: {ids:?}"
        );
        assert!(
            set.undeclared_fields.is_empty() && set.unusable_collection_entries.is_empty(),
            "every entry is read as data; got: {:?} / {:?}",
            set.undeclared_fields,
            set.unusable_collection_entries
        );
        let b1 = set.instances.iter().find(|i| i.id == "b1").expect("b1");
        for target in ["r1", "r2", "f1", "f2"] {
            assert!(
                b1.slot_values.iter().any(|sv| sv.values.iter().any(
                    |v| matches!(v, InstanceValue::Reference { target: t, .. } if t == target)
                )),
                "b1 holds an edge to {target}; got: {:?}",
                b1.slot_values
            );
        }
        assert!(
            b1.slot_values.iter().all(|sv| sv
                .values
                .iter()
                .all(|v| !matches!(v, InstanceValue::Unexpected(_)))),
            "a collection that loads leaves no unexpected-value residue; got: {:?}",
            b1.slot_values
        );

        // Cardinality decides multivalued-ness the same way it does
        // everywhere else: `maximum_cardinality: 3` admits the dict
        // spelling without a `multivalued` flag, and `maximum_cardinality:
        // 1` keeps a flagged slot single-valued, so its mapping is one
        // inline record, never a dict.
        let data: serde_norway::Value = serde_norway::from_str(
            "\
id: est
buildings:
  - id: b2
    bins:
      n1: {area: 4}
    prime: {id: p1, area: 2}
",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let ids: Vec<&str> = set.instances.iter().map(|i| i.id.as_str()).collect();
        for id in ["n1", "p1"] {
            assert!(
                set.instances.iter().any(|i| i.id == id),
                "{id} loads under cardinality-spelled arity; got: {ids:?}"
            );
        }
        assert!(
            set.unusable_collection_entries.is_empty(),
            "neither spelling is refused; got: {:?}",
            set.unusable_collection_entries
        );

        // A dict whose every entry is unusable still marks the slot as
        // authored, so a required-slot check cannot call it absent.
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nbuildings:\n  - id: b3\n    rooms:\n      area: 4\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.record.as_deref() == Some("b3") && u.slot == "rooms"),
            "the finding names its holding record; got: {:?}",
            set.unusable_collection_entries
        );
        let b3 = set.instances.iter().find(|i| i.id == "b3").expect("b3");
        assert!(
            b3.slot_values.iter().any(|sv| sv.slot == "rooms"
                && sv
                    .values
                    .iter()
                    .any(|v| matches!(v, InstanceValue::Unexpected(ValueShape::UnusableEntry)))),
            "the authored-but-unusable value is present on the record; got: {:?}",
            b3.slot_values
        );

        // A record's own slot refuses the list-wrapped dict the same way
        // the container does, naming its holder.
        let data: serde_norway::Value = serde_norway::from_str(
            "\
id: est
buildings:
  - id: b4
    rooms:
      - r4: {area: 9}
        r5: {area: 12}
",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances
                .iter()
                .any(|i| i.id == "r4" || i.id.starts_with("Room-")),
            "neither a phantom nor a guessed record builds; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.slot == "rooms"
                    && u.record.as_deref() == Some("b4")
                    && u.reason.contains("its own entry")),
            "the wrapped dict is reported against its holder; got: {:?}",
            set.unusable_collection_entries
        );
        let b4 = set.instances.iter().find(|i| i.id == "b4").expect("b4");
        assert!(
            b4.slot_values.iter().any(|sv| sv.slot == "rooms"
                && sv
                    .values
                    .iter()
                    .any(|v| matches!(v, InstanceValue::Unexpected(_)))),
            "the authored value stays visible on the record; got: {:?}",
            b4.slot_values
        );

        // One more stray bracket is a list where a record belongs, the
        // shape LinkML refuses, and a dict at a single-valued class slot
        // is the wrapped-dict mistake without a list.
        let read = |yaml: &str| {
            InstanceSet::from_linkml_data(&schema, &serde_norway::from_str(yaml).expect("data"))
        };
        let nested = read(
            "id: est\nbuildings:\n  - id: b5\n    rooms:\n      - - r6: {area: 9}\n          \
             r7: {area: 12}\n",
        );
        let b5 = nested.instances.iter().find(|i| i.id == "b5").expect("b5");
        assert_eq!(
            b5.values_at("rooms").collect::<Vec<_>>(),
            vec![&InstanceValue::Unexpected(ValueShape::List)],
            "a list inside the list loads nothing and keeps its shape on the record"
        );
        let single = read(
            "id: est\nbuildings:\n  - id: b5\n    prime:\n      p1: {area: 1}\n      p2: {area: \
             2}\n",
        );
        for set in [&nested, &single] {
            assert!(
                set.instances
                    .iter()
                    .all(|i| i.id == "b5" || i.id == "est" || i.types == vec!["Root"]),
                "no phantom or guessed record builds; got: {:?}",
                set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
            );
        }
        assert!(
            single
                .unusable_collection_entries
                .iter()
                .any(|u| u.record.as_deref() == Some("b5")),
            "the mistake is reported against its holder; got: {:?}",
            single.unusable_collection_entries
        );
    }

    #[test]
    fn empty_without_a_tree_root_class() {
        let mut schema = wine_schema();
        for class in schema.classes.values_mut() {
            class.tree_root = false;
        }
        let data: serde_norway::Value =
            serde_norway::from_str("wines:\n  - id: x\n").expect("parse data");
        assert!(InstanceSet::from_linkml_data(&schema, &data).is_empty());
    }

    /// Multivalued slots, the description field, and the no-name label
    /// fallback — the branches the wine happy-path doesn't exercise.
    #[test]
    fn from_linkml_data_handles_multivalued_slots_and_description() {
        const SCHEMA: &str = "\
name: Graph
default_range: string
classes:
  Container:
    tree_root: true
    attributes:
      nodes:
        range: Node
        multivalued: true
  Node:
    attributes:
      id:
        identifier: true
      description: {}
      active:
        range: boolean
      score:
        range: integer
      weight:
        range: float
      tags:
        range: string
        multivalued: true
      links:
        range: Node
        multivalued: true
";
        let schema: SchemaDefinition = serde_norway::from_str(SCHEMA).expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "\
nodes:
  - id: a
    description: The first node.
    active: true
    score: 5
    weight: 1.5
    tags:
      - alpha
      - beta
    links:
      - b
      - c
      - id: d
  - id: b
  - id: c
",
        )
        .expect("data");

        let set = InstanceSet::from_linkml_data(&schema, &data);
        // The inlined object under `links` becomes its own record.
        assert_eq!(set.instances.len(), 4, "a, b, c, and the inlined d");
        assert!(
            set.instances.iter().any(|i| i.id == "d"),
            "inlined d exists"
        );

        let a = set.instances.iter().find(|i| i.id == "a").expect("node a");

        // A record with no name/label/title slot falls back to a
        // capitalize-first label of its id.
        assert_eq!(a.label, "A");
        // The description field is captured once, as the record's description —
        // not duplicated into the literal assertions.
        assert_eq!(a.description.as_deref(), Some("The first node."));
        // Boolean and numeric scalars render as literal assertions, alongside
        // one literal per element of a multivalued type-ranged slot.
        assert_eq!(
            a.literals,
            [
                ("active".to_string(), "true".to_string()),
                ("score".to_string(), "5".to_string()),
                ("tags".to_string(), "alpha".to_string()),
                ("tags".to_string(), "beta".to_string()),
                ("weight".to_string(), "1.5".to_string()),
            ]
        );
        // A multivalued class-ranged slot yields one reference edge per element,
        // including the inlined object (edged to by its id).
        assert_eq!(
            a.references.len(),
            3,
            "two id refs + one inlined → three edges"
        );
        assert_eq!(a.references[0].target, "b");
        assert_eq!(a.references[1].target, "c");
        assert_eq!(a.references[2].target, "d");
        assert!(
            a.references.iter().all(|r| r.property == "links"),
            "each edge carries the slot as its property label"
        );

        // The typed slot_values retain each scalar's kind (bool, integer) and
        // group a multivalued slot's elements under one entry.
        let slot = |name: &str| a.slot_values.iter().find(|sv| sv.slot == name).cloned();
        assert_eq!(
            slot("active").expect("active").values,
            [InstanceValue::Scalar(ScalarValue::Boolean(true))]
        );
        assert_eq!(
            slot("score").expect("score").values,
            [InstanceValue::Scalar(ScalarValue::Integer(5))]
        );
        assert_eq!(
            slot("weight").expect("weight").values,
            [InstanceValue::Scalar(ScalarValue::Float(1.5))]
        );
        assert_eq!(
            slot("tags").expect("tags").values,
            [
                InstanceValue::Scalar(ScalarValue::String("alpha".to_string())),
                InstanceValue::Scalar(ScalarValue::String("beta".to_string())),
            ],
            "a multivalued slot's elements group under one entry"
        );
        assert_eq!(
            slot("links").expect("links").values,
            [
                InstanceValue::Reference {
                    target: "b".to_string(),
                    held: false,
                    written: ValueShape::String,
                },
                InstanceValue::Reference {
                    target: "c".to_string(),
                    held: false,
                    written: ValueShape::String,
                },
                InstanceValue::Reference {
                    target: "d".to_string(),
                    held: true,
                    written: ValueShape::Object,
                },
            ],
            "an inlined element's edge is containment; by-id elements are citations"
        );
    }

    /// A root with a shelf and its items: the shape the field-key and
    /// collection-entry reports are exercised on, here and in the verifier.
    const SHELVED_SCHEMA: &str = include_str!("../tests/fixtures/shelved.yaml");

    #[test]
    fn a_single_valued_container_slot_materializes_or_cites() {
        let schema: SchemaDefinition = serde_norway::from_str(SHELVED_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nmain_shelf:\n  id: s1\n  held:\n    - {id: w1}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);

        let mut ids: Vec<&str> = set.instances.iter().map(|i| i.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec!["est", "s1", "w1"], "no per-field phantom records");
        let root = set.instances.iter().find(|i| i.id == "est").expect("est");
        assert_eq!(
            root.slot_values
                .iter()
                .find(|sv| sv.slot == "main_shelf")
                .expect("main_shelf recorded")
                .values,
            [InstanceValue::Reference {
                target: "s1".to_string(),
                held: true,
                written: ValueShape::Object,
            }],
            "the container's edge to the record it materialized is containment"
        );

        let schema: SchemaDefinition = serde_norway::from_str(SHELVED_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nshelves:\n  - {id: s1}\nmain_shelf: s1\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);

        let root = set.instances.iter().find(|i| i.id == "est").expect("est");
        assert_eq!(
            root.slot_values
                .iter()
                .find(|sv| sv.slot == "main_shelf")
                .expect("main_shelf recorded")
                .values,
            [InstanceValue::Reference {
                target: "s1".to_string(),
                held: false,
                written: ValueShape::String,
            }],
            "citing an existing record by id is not containment"
        );
        assert!(
            root.references
                .iter()
                .any(|r| r.property == "main_shelf" && r.target == "s1"),
            "the citation draws a display edge; got: {:?}",
            root.references
        );
    }

    #[test]
    fn a_type_designator_names_the_union_member_outright() {
        // Both members designate via `kind`, so key-matching alone ties.
        const DESIGNATED_UNION_SCHEMA: &str = "\
id: https://example.org/estate
name: Estate
default_prefix: est
prefixes:
  est: https://example.org/estate/
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      things:
        multivalued: true
        any_of:
          - range: Shelf
          - range: Crate
  Shelf:
    attributes:
      id:
        identifier: true
      kind:
        designates_type: true
      held:
        range: string
  Crate:
    attributes:
      id:
        identifier: true
      kind:
        designates_type: true
      weight:
        range: integer
";
        let schema: SchemaDefinition =
            serde_norway::from_str(DESIGNATED_UNION_SCHEMA).expect("schema");

        let data: serde_norway::Value = serde_norway::from_str(
            "id: est\nthings:\n  - {id: x1, kind: Crate, held: misleading}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let x1 = set.instances.iter().find(|i| i.id == "x1").expect("x1");
        assert_eq!(
            x1.types,
            vec!["Crate"],
            "an authored designator beats a key that scores for another member"
        );

        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - {id: x2, kind: Basket, held: y}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "x2"),
            "a designator naming no member must not fall back to guessing; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.reason.contains("type designator")),
            "the report names the mechanism that can fix it; got: {:?}",
            set.unusable_collection_entries
        );

        // LinkML refuses a designator set to null at a union too
        // (`conformance/probe_null_values.py`).
        for value in ["42", "null"] {
            let data: serde_norway::Value = serde_norway::from_str(&format!(
                "id: est\nthings:\n  - {{id: x3, kind: {value}, held: y}}\n"
            ))
            .expect("data");
            let set = InstanceSet::from_linkml_data(&schema, &data);
            assert!(
                !set.instances.iter().any(|i| i.id == "x3"),
                "a designator set to {value} is explicit-but-unusable, never a guess; got: {:?}",
                set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
            );
            assert!(
                !set.unusable_collection_entries.is_empty(),
                "a designator set to {value} is reported, not dropped"
            );
        }

        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - {id: c2, kind: est:Crate}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let c2 = set
            .instances
            .iter()
            .find(|i| i.id == "c2")
            .unwrap_or_else(|| {
                panic!("the designator accepts the class IRI or CURIE; got: {set:?}")
            });
        assert_eq!(c2.types, vec!["Crate"]);

        // A value naming a member's subclass chooses that member and
        // builds as the named subclass — the same answer the single-class
        // range gives the same record.
        let subclassed = DESIGNATED_UNION_SCHEMA
            .replace("  Crate:\n", "  SteelCrate:\n    is_a: Crate\n  Crate:\n");
        let schema: SchemaDefinition = serde_norway::from_str(&subclassed).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - {id: sc1, kind: SteelCrate}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let sc1 = set
            .instances
            .iter()
            .find(|i| i.id == "sc1")
            .unwrap_or_else(|| panic!("a subclass designation loads at a union too; got: {set:?}"));
        assert_eq!(sc1.types, vec!["SteelCrate"]);

        // Nested members make a subclass designation reach both families:
        // that names no single member, so it stays a conflict.
        const NESTED_MEMBERS_SCHEMA: &str = "\
name: Kennel
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      residents:
        multivalued: true
        any_of:
          - range: Animal
          - range: Dog
  Animal:
    attributes:
      id:
        identifier: true
      kind:
        designates_type: true
  Dog:
    is_a: Animal
  Puppy:
    is_a: Dog
";
        let schema: SchemaDefinition =
            serde_norway::from_str(NESTED_MEMBERS_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: k\nresidents:\n  - {id: p1, kind: Puppy}\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "p1"),
            "a value in several members' families picks no one member; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            !set.unusable_collection_entries.is_empty(),
            "the overlapping designation is reported"
        );
        let data: serde_norway::Value =
            serde_norway::from_str("id: k\nresidents:\n  - {id: d1, kind: Dog}\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let d1 = set.instances.iter().find(|i| i.id == "d1").expect("d1");
        assert_eq!(
            d1.types,
            vec!["Dog"],
            "a value naming a member directly is that member, families notwithstanding"
        );

        // Members with designators of their own: one member's key never
        // resolves through another member's family — an unanswerable
        // value on it is a report — and a member with no designator at
        // all cannot be chosen through someone else's key.
        const TWO_KEYS_SCHEMA: &str = "\
name: Shelter
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      wards:
        multivalued: true
        any_of:
          - range: Dog
          - range: Cat
      lots:
        multivalued: true
        any_of:
          - range: Yard
          - range: Barn
  Dog:
    attributes:
      id:
        identifier: true
      dog_kind:
        designates_type: true
  Cat:
    attributes:
      id:
        identifier: true
      cat_kind:
        designates_type: true
  Kitten:
    is_a: Cat
  Yard:
    attributes:
      id:
        identifier: true
      area:
        range: integer
  Barn:
    attributes:
      id:
        identifier: true
      barn_kind:
        designates_type: true
  SideYard:
    is_a: Yard
";
        let schema: SchemaDefinition = serde_norway::from_str(TWO_KEYS_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: sh\nwards:\n  - {id: k1, dog_kind: Kitten}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "k1"),
            "Dog's key cannot choose through Cat's family; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.slot == "wards"),
            "the cross-member designation is reported; got: {:?}",
            set.unusable_collection_entries
        );
        let data: serde_norway::Value =
            serde_norway::from_str("id: sh\nlots:\n  - {id: y1, barn_kind: SideYard}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "y1"),
            "a member without a designator is never chosen through another's key; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );

        // A shared IRI among one member's own subclasses blurs which
        // subclass, never which member: the record loads as the member,
        // exactly as it would at a single-class range, and conformance
        // judges the value.
        const BLURRED_SUBCLASS_SCHEMA: &str = "\
name: Depot
default_prefix: dp
prefixes:
  dp: https://example.org/depot/
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      units:
        multivalued: true
        any_of:
          - range: Hall
          - range: Silo
  Hall:
    attributes:
      id:
        identifier: true
      kind:
        designates_type: true
  HallA:
    is_a: Hall
    class_uri: dp:Widget
  HallB:
    is_a: Hall
    class_uri: dp:Widget
  Silo:
    attributes:
      id:
        identifier: true
      kind:
        designates_type: true
";
        let schema: SchemaDefinition =
            serde_norway::from_str(BLURRED_SUBCLASS_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: dp\nunits:\n  - {id: h1, kind: dp:Widget}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let h1 = set
            .instances
            .iter()
            .find(|i| i.id == "h1")
            .unwrap_or_else(|| {
                panic!("a blurred subclass still loads as its member; got: {set:?}")
            });
        assert_eq!(
            h1.types,
            vec!["Hall"],
            "which subclass is blurred, which member is not"
        );

        // Two members declaring the same class_uri: an IRI designator
        // naming it names both, and a designation must name one thing.
        let shared_iri_schema = DESIGNATED_UNION_SCHEMA
            .replace("  Shelf:\n", "  Shelf:\n    class_uri: est:Thing\n")
            .replace("  Crate:\n", "  Crate:\n    class_uri: est:Thing\n");
        let schema: SchemaDefinition = serde_norway::from_str(&shared_iri_schema).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - {id: x4, kind: est:Thing}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "x4"),
            "an IRI naming several members is a conflict, never a pick; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            !set.unusable_collection_entries.is_empty(),
            "the ambiguous designation is reported"
        );
    }

    #[test]
    fn a_designator_on_one_member_does_not_hijack_the_others() {
        // Shelf designates via `kind`; Crate carries `kind` as an ordinary
        // slot and designates via `category` instead.
        const MIXED_DESIGNATOR_SCHEMA: &str = "\
id: https://example.org/estate
name: Estate
default_prefix: est
prefixes:
  est: https://example.org/estate/
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      things:
        multivalued: true
        any_of:
          - range: Shelf
          - range: Crate
  Shelf:
    attributes:
      id:
        identifier: true
      kind:
        designates_type: true
      held:
        range: string
  Crate:
    attributes:
      id:
        identifier: true
      kind:
        range: string
      category:
        designates_type: true
      weight:
        range: integer
";
        let schema: SchemaDefinition =
            serde_norway::from_str(MIXED_DESIGNATOR_SCHEMA).expect("schema");

        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - {id: c3, kind: wooden, weight: 3}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let c3 = set
            .instances
            .iter()
            .find(|i| i.id == "c3")
            .unwrap_or_else(|| {
                panic!("a key that is ordinary for the true member stays data; got: {set:?}")
            });
        assert_eq!(
            c3.types,
            vec!["Crate"],
            "the key heuristic still decides when no designator resolves"
        );

        let data: serde_norway::Value = serde_norway::from_str(
            "id: est\nthings:\n  - {id: c4, kind: wooden, category: Crate}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let c4 = set.instances.iter().find(|i| i.id == "c4").expect("c4");
        assert_eq!(
            c4.types,
            vec!["Crate"],
            "every member's designator is consulted, not just the first's"
        );

        let data: serde_norway::Value = serde_norway::from_str(
            "id: est\nthings:\n  - {id: x5, kind: Shelf, category: Crate}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "x5"),
            "two designators naming different members conflict, never a pick; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );

        // A compact SimpleDict entry: excluding the designator, Shelf has
        // exactly one open slot (`held`), so the entry still loads.
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  s5: aisle-9\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let s5 = set
            .instances
            .iter()
            .find(|i| i.id == "s5")
            .unwrap_or_else(|| panic!("a designator is not an open slot; got: {set:?}"));
        assert_eq!(s5.types, vec!["Shelf"]);

        // `category` is unanswerable and Shelf never carries it, so no
        // member reads it as plain data — the refusal stands even though
        // the key heuristic alone would have scored Crate ahead.
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - {id: x6, category: Basket}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "x6"),
            "a member without the key cannot turn the refusal into a guess; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.slot == "things"),
            "the unanswerable designation is reported; got: {:?}",
            set.unusable_collection_entries
        );

        // Subclasses widen what a designator can name, but never a key
        // some member reads as plain data: `kind` is ordinary for Crate,
        // so a Crate whose kind coincides with a Shelf subclass stays a
        // Crate by its own fields.
        let subclassed = MIXED_DESIGNATOR_SCHEMA.replace(
            "  Crate:\n",
            "  Cubby:\n    is_a: Shelf\n  WireShelf:\n    is_a: Shelf\n  Crate:\n",
        );
        let schema: SchemaDefinition = serde_norway::from_str(&subclassed).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - {id: probe1, kind: Cubby, weight: 3}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let probe1 = set
            .instances
            .iter()
            .find(|i| i.id == "probe1")
            .unwrap_or_else(|| panic!("plain data does not hijack the record; got: {set:?}"));
        assert_eq!(
            probe1.types,
            vec!["Crate"],
            "a data value coinciding with another member's subclass stays data"
        );

        // A designator key can only name its own members' subclasses:
        // Crate's `category` naming a Shelf subclass answers nothing, and
        // an unanswerable all-designator key is a report, never a
        // silently plain-typed record.
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - {id: s9, category: WireShelf}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "s9"),
            "another member's subclass under this key picks nothing; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.slot == "things"),
            "the cross-member designation is reported; got: {:?}",
            set.unusable_collection_entries
        );
    }

    #[test]
    fn a_designator_names_a_subclass_of_the_declared_range() {
        // LinkML's canonical single-class designator use: at
        // `range: Animal`, the authored `kind` names which subclass the
        // record instantiates.
        const SUBCLASS_DESIGNATED_SCHEMA: &str = "\
name: Menagerie
default_prefix: ex
prefixes:
  ex: https://example.org/zoo/
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      pets:
        range: Animal
        multivalued: true
      companion:
        range: Animal
  Animal:
    attributes:
      id:
        identifier: true
      kind:
        designates_type: true
  Dog:
    is_a: Animal
    attributes:
      bark:
        range: string
  Cat:
    is_a: Animal
    attributes:
      purr:
        range: string
  Rock:
    attributes:
      id:
        identifier: true
";
        let schema: SchemaDefinition =
            serde_norway::from_str(SUBCLASS_DESIGNATED_SCHEMA).expect("schema");

        // List, dict, and single-valued spellings all re-type; the CURIE
        // form names the subclass as well as the bare name does.
        let data: serde_norway::Value = serde_norway::from_str(
            "\
id: zoo
pets:
  - {id: d1, kind: Dog, bark: loud}
  - {id: c1, kind: ex:Cat}
companion: {id: d2, kind: Dog, bark: soft}
",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        for (id, class) in [("d1", "Dog"), ("c1", "Cat"), ("d2", "Dog")] {
            let record = set
                .instances
                .iter()
                .find(|i| i.id == id)
                .unwrap_or_else(|| panic!("{id} loads; got: {set:?}"));
            assert_eq!(
                record.types,
                vec![class],
                "{id} instantiates the subclass its designator names"
            );
        }
        assert!(
            set.undeclared_fields.is_empty(),
            "a subclass's own fields are declared fields; got: {:?}",
            set.undeclared_fields
        );

        let data: serde_norway::Value =
            serde_norway::from_str("id: zoo\npets:\n  d3: {kind: Dog, bark: low}\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let d3 = set.instances.iter().find(|i| i.id == "d3").expect("d3");
        assert_eq!(d3.types, vec!["Dog"], "the dict spelling re-types too");

        // A value naming no descendant leaves the declared range standing
        // — whether it names nothing at all or a class outside the family
        // — the record still loads, and conformance, not loading, judges
        // the value.
        let data: serde_norway::Value = serde_norway::from_str(
            "id: zoo\npets:\n  - {id: a1, kind: Hamster}\n  - {id: a2, kind: Rock}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        for id in ["a1", "a2"] {
            let record = set.instances.iter().find(|i| i.id == id).expect(id);
            assert_eq!(
                record.types,
                vec!["Animal"],
                "{id} stays the declared range, never an out-of-family class"
            );
        }
        assert!(
            set.unusable_collection_entries.is_empty(),
            "an unanswerable subclass designator is not a refusal; got: {:?}",
            set.unusable_collection_entries
        );
    }

    #[test]
    fn a_vessel_root_reports_a_designator_miss() {
        const VESSEL_DESIGNATED_SCHEMA: &str = "\
name: Estate
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      thing:
        any_of:
          - range: Shelf
          - range: Crate
  Shelf:
    attributes:
      id:
        identifier: true
      kind:
        designates_type: true
      held:
        range: string
  Crate:
    attributes:
      id:
        identifier: true
      kind:
        designates_type: true
      weight:
        range: integer
";
        let schema: SchemaDefinition =
            serde_norway::from_str(VESSEL_DESIGNATED_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("thing: {id: x6, kind: Basket}\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "x6"),
            "got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            !set.unusable_collection_entries.is_empty(),
            "the miss is reported even with no container record to carry it"
        );

        // A list under the same single-valued slot is the wrong shape
        // (`conformance/probe_value_arity.py`): none of its entries builds.
        let data: serde_norway::Value = serde_norway::from_str(
            "thing:\n  - {id: v1, kind: Crate, weight: 2}\n  - {id: x7, kind: Basket}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            (
                set.instances.len(),
                set.vessel
                    .as_ref()
                    .map(|v| v.values_at("thing").cloned().collect::<Vec<_>>())
            ),
            (0, Some(vec![InstanceValue::Unexpected(ValueShape::List)])),
            "a list where one record belongs builds nothing and keeps its shape; got: {set:?}"
        );
    }

    #[test]
    fn id_collisions_are_reported_wherever_they_hide() {
        let schema: SchemaDefinition = serde_norway::from_str(SHELVED_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: s1\nshelves:\n  - {id: s1}\n  - {id: s2}\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);

        assert_eq!(set.duplicate_ids, vec!["s1"], "the collision is reported");
        assert_eq!(set.root_record, None, "no record is promoted to container");
        let s1 = set.instances.iter().find(|i| i.id == "s1").expect("s1");
        assert!(
            !s1.slot_values.iter().any(|sv| sv.slot == "shelves"),
            "the contained record must not absorb the container's edges; got: {:?}",
            s1.slot_values
        );

        let schema: SchemaDefinition = serde_norway::from_str(SHELVED_SCHEMA).expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: est\nshelves:\n  - {id: s1, held: [{id: dup}]}\n  - {id: dup, held: [{id: i9}]}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            set.duplicate_ids,
            vec!["dup"],
            "the second shelf's authored content was discarded, which must be reported"
        );

        let schema: SchemaDefinition = serde_norway::from_str(SHELVED_SCHEMA).expect("schema");
        // x exists as an Item; the Shelf-ranged slot restates its id with
        // no content of its own, so only the class conflict flags it.
        let data: serde_norway::Value = serde_norway::from_str(
            "id: est\nshelves:\n  - {id: s1, held: [{id: x}]}\n  - {id: s2, next: {id: x}}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(set.duplicate_ids, vec!["x"]);

        let schema: SchemaDefinition = serde_norway::from_str(SHELVED_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nshelves:\n  - {id: s1}\n  - {id: s1}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            set.duplicate_ids,
            vec!["s1"],
            "two top-level claims on one id are a collision even with identical content"
        );
    }

    const CLASS_UNION_SCHEMA: &str = "\
name: Estate
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      links:
        range: Link
        multivalued: true
  Link:
    attributes:
      id:
        identifier: true
      related:
        any_of:
          - range: Shelf
          - range: Crate
  Shelf:
    attributes:
      id:
        identifier: true
      held:
        range: string
  Crate:
    attributes:
      id:
        identifier: true
      weight:
        range: integer
";

    #[test]
    fn an_inline_mapping_at_a_class_union_builds_when_fields_name_one_member() {
        let schema: SchemaDefinition = serde_norway::from_str(CLASS_UNION_SCHEMA).expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: est\nlinks:\n  - {id: l1, related: {id: s1, held: aisle-3}}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let s1 = set
            .instances
            .iter()
            .find(|i| i.id == "s1")
            .unwrap_or_else(|| panic!("s1 built as the one covering member; got: {set:?}"));
        assert_eq!(s1.types, vec!["Shelf"], "held names Shelf, not Crate");
        let l1 = set.instances.iter().find(|i| i.id == "l1").expect("l1");
        assert_eq!(
            l1.slot_values
                .iter()
                .find(|sv| sv.slot == "related")
                .expect("related recorded")
                .values,
            [InstanceValue::Reference {
                target: "s1".to_string(),
                held: true,
                written: ValueShape::Object,
            }]
        );

        let schema: SchemaDefinition = serde_norway::from_str(CLASS_UNION_SCHEMA).expect("schema");
        // `{id}` fits Shelf and Crate equally, so the class stays ambiguous.
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nlinks:\n  - {id: l1, related: {id: a1}}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "a1"),
            "no record is built by guessing a class"
        );
        let l1 = set.instances.iter().find(|i| i.id == "l1").expect("l1");
        assert_eq!(
            l1.slot_values
                .iter()
                .find(|sv| sv.slot == "related")
                .expect("related recorded")
                .values,
            [InstanceValue::Unexpected(ValueShape::Object)]
        );

        let schema: SchemaDefinition = serde_norway::from_str(CLASS_UNION_SCHEMA).expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: est\nlinks:\n  - {id: l1, related: {id: s1, held: aisle-3, note: oops}}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let s1 = set
            .instances
            .iter()
            .find(|i| i.id == "s1")
            .unwrap_or_else(|| panic!("held names Shelf over Crate; got: {set:?}"));
        assert_eq!(s1.types, vec!["Shelf"]);
        assert!(
            set.undeclared_fields
                .iter()
                .any(|f| f.record == "s1" && f.field == "note"),
            "the unknown field is a named diagnostic, not a forfeit; got: {:?}",
            set.undeclared_fields
        );
    }

    #[test]
    fn duplicate_union_branches_naming_one_class_still_build() {
        const REPEATED_BRANCH_SCHEMA: &str = "\
name: Estate
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      links:
        range: Link
        multivalued: true
  Link:
    attributes:
      id:
        identifier: true
      related:
        any_of:
          - range: Shelf
          - range: Shelf
  Shelf:
    attributes:
      id:
        identifier: true
      held:
        range: string
";
        let schema: SchemaDefinition =
            serde_norway::from_str(REPEATED_BRANCH_SCHEMA).expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: est\nlinks:\n  - {id: l1, related: {id: s1, held: aisle-3}}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.instances.iter().any(|i| i.id == "s1"),
            "one class repeated across branches is one candidate; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
    }

    const UNION_CONTAINER_SCHEMA: &str = "\
name: Estate
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      things:
        multivalued: true
        any_of:
          - range: Shelf
          - range: Crate
  Shelf:
    attributes:
      id:
        identifier: true
      held:
        range: string
  Crate:
    attributes:
      id:
        identifier: true
      weight:
        range: integer
      label:
        range: string
";

    #[test]
    fn union_dict_entries_choose_their_member_or_are_reported() {
        let schema: SchemaDefinition =
            serde_norway::from_str(UNION_CONTAINER_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  s1: {held: aisle-3}\n  c1: {weight: 5}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let s1 = set
            .instances
            .iter()
            .find(|i| i.id == "s1")
            .unwrap_or_else(|| panic!("s1 loads from the dict entry; got: {set:?}"));
        assert_eq!(s1.types, vec!["Shelf"]);
        let c1 = set.instances.iter().find(|i| i.id == "c1").expect("c1");
        assert_eq!(c1.types, vec!["Crate"]);
        let root = set.instances.iter().find(|i| i.id == "est").expect("est");
        let things = root
            .slot_values
            .iter()
            .find(|sv| sv.slot == "things")
            .expect("things recorded");
        for id in ["s1", "c1"] {
            assert!(
                things.values.contains(&InstanceValue::Reference {
                    target: id.to_string(),
                    held: true,
                    written: ValueShape::Object,
                }),
                "the container holds `{id}` by role; got: {:?}",
                things.values
            );
        }

        let schema: SchemaDefinition =
            serde_norway::from_str(UNION_CONTAINER_SCHEMA).expect("schema");
        // Shelf has exactly one non-key slot, Crate has two — only Shelf
        // can say which slot the compact scalar fills.
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  s9: aisle-4\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let s9 = set
            .instances
            .iter()
            .find(|i| i.id == "s9")
            .unwrap_or_else(|| panic!("the compact entry expands as a Shelf; got: {set:?}"));
        assert_eq!(s9.types, vec!["Shelf"]);
        assert_eq!(
            s9.slot_values
                .iter()
                .find(|sv| sv.slot == "held")
                .expect("held filled")
                .values,
            [InstanceValue::Scalar(ScalarValue::String(
                "aisle-4".to_string()
            ))]
        );

        let schema: SchemaDefinition =
            serde_norway::from_str(UNION_CONTAINER_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  s1: {held: aisle-3}\n  a1: {}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.instances.iter().any(|i| i.id == "s1"),
            "one bad entry does not forfeit the collection; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            !set.instances.iter().any(|i| i.id == "a1"),
            "no record is built by guessing a class"
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.key.as_deref() == Some("a1")),
            "the unusable entry stays visible; got: {:?}",
            set.unusable_collection_entries
        );

        let schema: SchemaDefinition =
            serde_norway::from_str(UNION_CONTAINER_SCHEMA).expect("schema");
        // An un-wrapped inline record: `weight` is Crate's slot, not an id.
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  weight: 5\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "weight"),
            "no phantom record named after a field; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.key.as_deref() == Some("weight") && u.reason.contains("field")),
            "the report points at the wrapping, not the value; got: {:?}",
            set.unusable_collection_entries
        );

        let schema: SchemaDefinition =
            serde_norway::from_str(UNION_CONTAINER_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  s9: ~\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            !set.instances.iter().any(|i| i.id == "s9"),
            "a null cannot choose a class; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.key.as_deref() == Some("s9")),
            "got: {:?}",
            set.unusable_collection_entries
        );

        let schema: SchemaDefinition =
            serde_norway::from_str(UNION_CONTAINER_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  ? [5]\n  : {id: s1, held: x}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.instances.iter().any(|i| i.id == "s1"),
            "the record's own id carries it; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.slot == "things" && u.reason.contains("a list as its key")),
            "the discarded authored key is reported; got: {:?}",
            set.unusable_collection_entries
        );
    }

    const MIXED_UNION_SCHEMA: &str = "\
name: Estate
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      things:
        multivalued: true
        any_of:
          - range: Shelf
          - range: Crate
          - range: string
  Shelf:
    attributes:
      id:
        identifier: true
      held:
        range: string
  Crate:
    attributes:
      id:
        identifier: true
      weight:
        range: integer
      label:
        range: string
";

    #[test]
    fn a_mixed_union_collection_keeps_string_literals_as_scalars() {
        let schema: SchemaDefinition = serde_norway::from_str(MIXED_UNION_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - aisle-3\n  - {id: s1, held: x}\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let root = set.instances.iter().find(|i| i.id == "est").expect("est");
        let things = root
            .slot_values
            .iter()
            .find(|sv| sv.slot == "things")
            .expect("things recorded");
        assert!(
            things
                .values
                .contains(&InstanceValue::Scalar(ScalarValue::String(
                    "aisle-3".to_string()
                ))),
            "a string at a class+type union stays a literal; got: {:?}",
            things.values
        );
        assert!(
            set.instances.iter().any(|i| i.id == "s1"),
            "the record entry still builds"
        );
    }

    #[test]
    fn union_list_entries_cite_build_or_are_reported() {
        let schema: SchemaDefinition =
            serde_norway::from_str(UNION_CONTAINER_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - s9\n  - 5\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let root = set.instances.iter().find(|i| i.id == "est").expect("est");
        assert!(
            root.references.iter().any(|r| r.target == "s9"),
            "a bare id cites; got: {:?}",
            root.references
        );
        assert!(
            !root.references.iter().any(|r| r.target == "5"),
            "a number cites no record named by a string; got: {:?}",
            root.references
        );
        assert!(
            root.values_at("things")
                .any(|v| *v == InstanceValue::Unexpected(ValueShape::Number)),
            "the entry is kept as a value of the wrong kind, not dropped; got: {:?}",
            root.slot_values
        );

        let schema: SchemaDefinition =
            serde_norway::from_str(UNION_CONTAINER_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - [{id: s1, held: x}]\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            (
                set.instances.iter().any(|i| i.id == "s1"),
                set.unusable_collection_entries
                    .iter()
                    .map(|u| (u.slot.as_str(), u.reason.as_str()))
                    .collect::<Vec<_>>()
            ),
            (false, vec![("things", NESTED_LIST_REASON)]),
            "a list inside the collection's list builds nothing and is reported"
        );

        let schema: SchemaDefinition = serde_norway::from_str(&UNION_CONTAINER_SCHEMA.replace(
            "multivalued: true\n        any_of:",
            "multivalued: true\n        inlined_as_list: true\n        any_of:",
        ))
        .expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - true\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let root = set.instances.iter().find(|i| i.id == "est").expect("est");
        assert_eq!(
            (
                root.values_at("things").collect::<Vec<_>>(),
                set.unusable_collection_entries
                    .iter()
                    .map(|u| (u.slot.as_str(), u.reason.as_str()))
                    .collect::<Vec<_>>()
            ),
            (
                vec![&InstanceValue::Unexpected(ValueShape::UnusableEntry)],
                vec![(
                    "things",
                    "is a boolean; the slot holds its records inline, so an entry must be a record"
                )]
            ),
            "a scalar in a union list that holds its records inline is an unusable entry, not a \
             value of the wrong kind"
        );
    }

    #[test]
    fn a_non_string_container_field_key_is_reported_too() {
        let schema: SchemaDefinition = serde_norway::from_str(SHELVED_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\n2024: oops\nbogus: kept\nshelves: []\n")
                .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let entry = set
            .undeclared_fields
            .iter()
            .find(|f| f.field == "2024")
            .unwrap_or_else(|| panic!("got: {:?}", set.undeclared_fields));
        assert_eq!(
            entry.record, "est",
            "the finding names the container's authored id, not its class"
        );
        assert_eq!(entry.key_kind, Some(KeyKind::Quotable));
        assert!(
            set.undeclared_fields
                .iter()
                .any(|f| f.field == "bogus" && f.key_kind.is_none()),
            "an undeclared string key on the container is kept and reported, \
             exactly as on any record; got: {:?}",
            set.undeclared_fields
        );
    }

    #[test]
    fn identical_restatements_are_one_entity_not_a_collision() {
        let schema: SchemaDefinition = serde_norway::from_str(SHELVED_SCHEMA).expect("schema");
        // s1's inline child is restated by bare id: same edge, different
        // spelling, nothing lost.
        let data: serde_norway::Value = serde_norway::from_str(
            "id: est\nshelves:\n  - {id: s1, held: [{id: w1}]}\n  - {id: s2, next: {id: s1, held: [w1]}}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(set.duplicate_ids, Vec::<String>::new());

        let schema: SchemaDefinition = serde_norway::from_str(SHELVED_SCHEMA).expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: est\nshelves:\n  - {id: s1, held: [{id: w1}]}\n  - {id: s2, held: [{id: w1}]}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            set.duplicate_ids,
            Vec::<String>::new(),
            "restating a record by bare id discards nothing"
        );
    }

    #[test]
    fn an_any_of_class_ranged_container_slot_loads_its_records() {
        const ANY_OF_SCHEMA: &str = "\
name: Estate
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      things:
        multivalued: true
        any_of:
          - range: Shelf
  Shelf:
    attributes:
      id:
        identifier: true
";
        let schema: SchemaDefinition = serde_norway::from_str(ANY_OF_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  - {id: s1}\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.instances.iter().any(|i| i.id == "s1"),
            "the collection's records load through the slot's induced range; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
        let root = set.instances.iter().find(|i| i.id == "est").expect("est");
        assert_eq!(
            root.slot_values
                .iter()
                .find(|sv| sv.slot == "things")
                .expect("things recorded")
                .values,
            [InstanceValue::Reference {
                target: "s1".to_string(),
                held: true,
                written: ValueShape::Object,
            }]
        );
    }

    #[test]
    fn a_container_without_its_authored_identifier_is_not_emitted() {
        let schema: SchemaDefinition = serde_norway::from_str(SHELVED_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("shelves:\n  - {id: s1}\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert_eq!(
            set.root_record, None,
            "a declared but never-authored identifier fabricates no container"
        );
        assert_eq!(
            set.instances
                .iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            vec!["s1"],
            "no phantom record with a synthesized id"
        );
        assert_eq!(set.duplicate_ids, Vec::<String>::new());
    }

    /// `yaml` read against the depot schema, whose `Stamp` and `Size`
    /// declare no identifier or key.
    fn depot_set(yaml: &str) -> (SchemaDefinition, InstanceSet) {
        let schema: SchemaDefinition =
            serde_norway::from_str(include_str!("../tests/fixtures/depot.yaml")).expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(yaml).expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        (schema, set)
    }

    fn handles(set: &InstanceSet, anonymous: bool) -> Vec<&str> {
        set.instances
            .iter()
            .filter(|i| i.anonymous == anonymous)
            .map(|i| i.id.as_str())
            .collect()
    }

    #[test]
    fn a_record_with_no_identifier_is_anonymous_and_named_by_its_place() {
        let (_, set) = depot_set(
            "\
parcels:
  - id: p1
    size: {width: 3}
    stamps:
      - {name: north, value: 1}
      - {value: 2, size: {width: 4}}
stamps:
  - {name: loose}
",
        );
        assert_eq!(handles(&set, false), vec!["p1"]);
        assert_eq!(
            handles(&set, true),
            vec![
                "p1.size",
                "p1.stamps[0]",
                "p1.stamps[1]",
                "p1.stamps[1].size",
                "stamps[0]",
            ],
            "a single value, list entries, a record nested in one, and a vessel root's own"
        );
        assert_eq!(set.duplicate_ids, Vec::<String>::new());
    }

    #[test]
    fn an_anonymous_record_is_placed_under_the_nearest_record_holding_it() {
        let (_, set) = depot_set(
            "\
id: d1
stamps:
  - {name: loose}
parcels:
  - id: p1
    stamps:
      - {name: north}
",
        );
        assert_eq!(handles(&set, true), vec!["d1.stamps[0]", "p1.stamps[0]"]);
    }

    #[test]
    fn no_record_builds_from_a_list_its_slot_cannot_take() {
        let (_, set) = depot_set(
            "\
size: [{width: 3}]
either: [{width: 1}]
stamps: [[{name: nested}]]
",
        );
        assert_eq!(
            handles(&set, true),
            Vec::<&str>::new(),
            "no record builds from any of them"
        );
        let vessel = set
            .vessel
            .as_ref()
            .expect("the container's fields are read");
        for slot in ["size", "either"] {
            assert_eq!(
                vessel.values_at(slot).collect::<Vec<_>>(),
                vec![&InstanceValue::Unexpected(ValueShape::List)],
                "a list at the single-valued `{slot}` keeps only its shape"
            );
        }
        assert_eq!(
            set.unusable_collection_entries
                .iter()
                .map(|u| (u.slot.as_str(), u.reason.as_str()))
                .collect::<Vec<_>>(),
            vec![("stamps", NESTED_LIST_REASON)],
            "a list inside the collection's list is an unusable entry"
        );
    }

    #[test]
    fn an_anonymous_record_of_a_curie_named_holder_stays_in_the_dataset() {
        let (_, set) = depot_set("parcels:\n  - {id: 'depot:p1', size: {width: 3}}\n");
        assert_eq!(
            find(&set, "depot:p1").references,
            vec![Reference {
                property: "size".to_string(),
                target: "depot:p1.size".to_string(),
                external: false,
            }],
            "the holder's prefix is part of the place, not a namespace the size lives in"
        );
        assert_eq!(set.external_references, Vec::new());
    }

    #[test]
    fn a_record_that_omits_its_key_is_anonymous_and_unscoped() {
        let (_, set) = depot_set("id: d1\ntags:\n  - {code: t1}\n  - {note: unkeyed}\n");
        let scopes: Vec<(&str, bool, Option<&str>)> = set
            .instances
            .iter()
            .filter(|i| i.types == ["Tag"])
            .map(|i| (i.id.as_str(), i.anonymous, i.scope.as_deref()))
            .collect();
        assert_eq!(
            scopes,
            vec![
                ("d1.tags[1]", true, None),
                ("t1", false, Some("https://example.org/depot/d1")),
            ]
        );
    }

    #[test]
    fn a_holder_references_its_anonymous_record_by_handle() {
        let (_, set) = depot_set("parcels:\n  - {id: p1, size: {width: 3}}\n");
        assert_eq!(
            find(&set, "p1").slot_values,
            vec![
                SlotValue {
                    slot: "id".to_string(),
                    values: vec![InstanceValue::Scalar(ScalarValue::String("p1".to_string()))],
                },
                SlotValue {
                    slot: "size".to_string(),
                    values: vec![InstanceValue::Reference {
                        target: "p1.size".to_string(),
                        held: true,
                        written: ValueShape::Object,
                    }],
                },
            ]
        );
    }

    #[test]
    fn anonymous_records_sharing_a_name_stay_separate() {
        let (_, set) = depot_set(
            "\
parcels:
  - id: p1
    stamps:
      - {name: north, value: 1}
      - {name: north, value: 2}
",
        );
        let stamps: Vec<(&str, &str, Vec<&str>)> = set
            .instances
            .iter()
            .filter(|i| i.anonymous)
            .map(|i| {
                let values = i.literals.iter().map(|(_, value)| value.as_str());
                (i.id.as_str(), i.label.as_str(), values.collect())
            })
            .collect();
        assert_eq!(
            stamps,
            vec![
                ("p1.stamps[0]", "north", vec!["1"]),
                ("p1.stamps[1]", "north", vec!["2"]),
            ],
            "the name is each record's label, not an identity the two share"
        );
        assert_eq!(
            set.duplicate_ids,
            Vec::<String>::new(),
            "a class that declares no identifier has none to duplicate"
        );
    }

    #[test]
    fn an_anonymous_record_without_a_name_is_labeled_by_its_place() {
        let (_, set) = depot_set("parcels:\n  - {id: p1, size: {width: 3}}\n");
        assert_eq!(find(&set, "p1.size").label, "p1.size");
    }

    #[test]
    fn a_key_on_a_class_with_no_identifier_is_reported_and_names_nothing() {
        let (_, set) = depot_set(
            "\
parcels:
  - id: p1
    stamps:
      \"1\": {value: 10}
      north: {value: 20}
",
        );
        assert_eq!(handles(&set, true), vec!["p1.stamps[0]", "p1.stamps[1]"]);
        let reported: Vec<(Option<&str>, &str, Option<&str>)> = set
            .unusable_collection_entries
            .iter()
            .map(|u| (u.record.as_deref(), u.slot.as_str(), u.key.as_deref()))
            .collect();
        assert_eq!(
            reported,
            vec![
                (Some("p1"), "stamps", Some("1")),
                (Some("p1"), "stamps", Some("north")),
            ],
            "each key the records load without is reported"
        );
        assert!(
            set.unusable_collection_entries
                .iter()
                .all(|u| u.reason.contains("`Stamp`")),
            "the report names the class that has nothing for a key to be; got: {:?}",
            set.unusable_collection_entries
        );
    }

    #[test]
    fn a_key_on_a_class_with_an_identifier_is_the_records_id_and_not_reported() {
        let (_, set) = depot_set("parcels:\n  p1: {size: {width: 3}}\n");
        assert_eq!(handles(&set, false), vec!["p1"]);
        assert_eq!(set.unusable_collection_entries, Vec::new());
    }

    #[test]
    fn a_record_that_omits_its_identifier_is_anonymous() {
        let (_, set) = depot_set("parcels:\n  - {id: p1}\n  - {size: {width: 3}}\n");
        assert_eq!(handles(&set, false), vec!["p1"]);
        assert_eq!(handles(&set, true), vec!["parcels[1]", "parcels[1].size"]);
    }

    #[test]
    fn a_number_authored_as_an_identifier_names_its_record() {
        let (_, set) = depot_set("parcels:\n  - {id: 42}\n");
        assert_eq!(handles(&set, false), vec!["42"]);
        assert_eq!(handles(&set, true), Vec::<&str>::new());
    }

    #[test]
    fn an_anonymous_record_has_no_iri() {
        let (schema, set) = depot_set("parcels:\n  - {id: p1, size: {width: 3}}\n");
        assert_eq!(instance_iri_string(&schema, find(&set, "p1.size")), None);
        assert_eq!(
            instance_iris_by_id(&schema, std::slice::from_ref(&set)),
            std::collections::BTreeMap::from([("p1", "https://example.org/depot/p1".to_string())]),
            "only an identified record is something a reference can resolve to"
        );
    }

    #[test]
    fn instance_iri_uses_a_resolved_iri_but_never_an_unresolved_one() {
        let schema = cellar_schema();
        let mut inst = crate::instances::Instance {
            id: "b1".to_string(),
            iri: Some("https://upstream.example/b1".to_string()),
            uri_unresolved: false,
            label: "b1".to_string(),
            description: None,
            types: vec![],
            literals: vec![],
            references: vec![],
            slot_values: vec![],
            scope: None,
            anonymous: false,
        };
        assert_eq!(
            instance_iri_string(&schema, &inst).as_deref(),
            Some("https://upstream.example/b1"),
            "a resolved carried IRI wins over minting"
        );
        // An unresolved IRI (a curie whose prefix never expanded) must NOT
        // be used verbatim — the id mints instead.
        inst.uri_unresolved = true;
        assert_eq!(
            instance_iri_string(&schema, &inst).as_deref(),
            Some("https://example.org/cellar/b1"),
            "an unresolved IRI falls back to minting from the id"
        );
    }

    #[test]
    fn instance_namespace_is_the_minting_base() {
        // The ownership test cross-graph resolution scopes by must be the
        // base bare-id minting expands under — the default prefix's
        // expansion, or the ontology fragment base without one.
        let schema = cellar_schema();
        assert_eq!(instance_namespace(&schema), "https://example.org/cellar/");
        let mut bare = SchemaDefinition::new("bare");
        bare.id = Some("https://example.org/bare".to_string());
        assert_eq!(
            instance_namespace(&bare),
            "https://example.org/bare#",
            "no default prefix falls back to the ontology fragment base"
        );
    }
}
