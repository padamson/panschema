//! Native LinkML instance-data validator.
//!
//! Checks a LinkML **instance-data** file (an A-box — a `tree_root` container
//! of records) against its schema's constraints and reports every violation.
//! Per ADR-008 it validates the **instance model** ([`InstanceSet`]), not any
//! on-disk format: [`validate_instances`] is the format-agnostic core, and a
//! thin per-format adapter ([`validate_instance_data`] for a LinkML file) reads
//! the data into the model first. The model's typed, slot-keyed `slot_values`
//! carry the untouched value kinds later slices need for `pattern`/bounds/enum
//! checks — fidelity the display-oriented `literals` (stringified) and the
//! still-incomplete JSON-Schema projection can't provide.

use crate::instances::{InstanceSet, InstanceValue, ScalarValue, ValueShape, scalar_to_display};
use crate::linkml::{
    EnumDefinition, RuleConditions, SchemaDefinition, SlotCondition, ValuePresence,
};
use crate::linkml_resolve::{
    StatedBound, StatedFacets, StatedPattern, effective_cardinality,
    resolve_effective_slots_with_provenance,
};
use regex::Regex;
use serde_norway::Value;
use std::fmt;

use crate::findings::{Finding, kind};
use crate::instances::DATASET;

/// A single way the data fails to conform to the schema.
#[derive(Debug, Clone, PartialEq)]
pub struct Violation {
    /// The offending record's identifier, or its place in the data when it
    /// has none (`p1.stamps[1]`), or `(root)` for the dataset itself. A
    /// record [`validate_record`] checks that has no identifier is
    /// `(record)`, and a record it holds is placed beneath that
    /// (`(record).contents[0]`).
    pub record: String,
    /// Which check failed, carrying what it found.
    pub kind: ViolationKind,
}

impl Violation {
    /// What is wrong, as a ready-to-print clause.
    pub fn detail(&self) -> String {
        self.kind.detail()
    }
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "instance `{}`: {}", self.record, self.detail())
    }
}

impl Finding for Violation {
    fn kind(&self) -> &'static str {
        self.kind.kind()
    }
    fn place(&self) -> Option<&str> {
        (self.record != DATASET).then_some(&self.record)
    }
    fn message(&self) -> String {
        self.to_string()
    }
}

/// The checks a record or dataset can fail, each carrying what it found.
/// Findings the instance model already reports as values are carried as
/// that value, so nothing the model recorded is lost here. Variants may be
/// added as checks are; match with a wildcard arm.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum ViolationKind {
    /// A required slot has no value on the record.
    RequiredSlotAbsent { class: String, slot: String },
    /// A multivalued slot holds fewer values than its declared minimum.
    FewerValuesThanMinimum {
        class: String,
        slot: String,
        count: usize,
        minimum: u32,
    },
    /// A multivalued slot holds more values than its declared maximum.
    MoreValuesThanMaximum {
        class: String,
        slot: String,
        count: usize,
        maximum: u32,
    },
    /// A type designator's value names a class other than the record's own.
    DesignatorNamesAnotherClass {
        class: String,
        slot: String,
        value: String,
    },
    /// A type designator holds a value that is not a string.
    DesignatorNotAString { class: String, slot: String },
    /// The schema's pattern for the slot is not a valid regular expression.
    InvalidPattern {
        class: String,
        slot: String,
        pattern: String,
        /// The type that states the pattern, where the slot reads it from
        /// its range's type.
        of_type: Option<String>,
    },
    /// An object at a union of class ranges names none of them by its fields.
    ObjectNamesNoClassRange {
        class: String,
        slot: String,
        ranges: Vec<String>,
    },
    /// A value whose shape the slot's range cannot take. `shape` is the
    /// instance reader's phrase for it (`an object`, `a number`), and
    /// `ranges` the declared range, empty when the slot declares none.
    ValueShapeOutsideRange {
        class: String,
        slot: String,
        shape: String,
        ranges: Vec<String>,
    },
    /// One value where a multivalued slot holds a list.
    ValueNotAList { class: String, slot: String },
    /// A reference whose target's class is not the slot's class range.
    ReferenceOutsideRange {
        class: String,
        slot: String,
        target: String,
        actual: String,
        range: String,
    },
    /// A reference into a union range whose target's class satisfies no
    /// member of the union.
    ReferenceOutsideUnion {
        class: String,
        slot: String,
        target: String,
        actual: String,
        ranges: Vec<String>,
    },
    /// A scalar whose kind matches none of the primitives the range demands.
    ScalarKindOutsideRange {
        class: String,
        slot: String,
        value: ScalarValue,
        ranges: Vec<String>,
        primitives: Vec<String>,
    },
    /// A value whose kind one of the slot's `any_of` branches admits, but
    /// which no branch accepts once each branch's own facets apply.
    ValueOutsideUnion {
        class: String,
        slot: String,
        value: ScalarValue,
        /// Each branch, as `verify` read it: its range and facets.
        branches: Vec<String>,
    },
    /// A value the slot's range enum does not permit.
    NotAPermissibleValue {
        class: String,
        slot: String,
        value: ScalarValue,
        enum_name: String,
    },
    /// A string the slot's pattern does not match.
    PatternMismatch {
        class: String,
        slot: String,
        value: String,
        pattern: String,
        /// The type that states the pattern, where the slot reads it from
        /// its range's type.
        of_type: Option<String>,
    },
    /// A number below the slot's declared minimum.
    BelowMinimum {
        class: String,
        slot: String,
        value: f64,
        minimum: f64,
        /// The type that states the minimum, where the slot reads it from
        /// its range's type.
        of_type: Option<String>,
    },
    /// A number above the slot's declared maximum.
    AboveMaximum {
        class: String,
        slot: String,
        value: f64,
        maximum: f64,
        /// The type that states the maximum, where the slot reads it from
        /// its range's type.
        of_type: Option<String>,
    },
    /// A non-numeric value at a slot that declares a numeric bound.
    NotNumericUnderBound {
        class: String,
        slot: String,
        value: ScalarValue,
        /// The type that states the bound, where the slot reads it from
        /// its range's type.
        of_type: Option<String>,
    },
    /// A value of a specializing slot that its parent slot does not hold.
    OutsideSpecializedSlot {
        class: String,
        slot: String,
        value: InstanceValue,
        parent: String,
    },
    /// A rule whose precondition holds and whose postcondition on `slot`
    /// fails. The rule is its 0-based position in the class and its title.
    RulePostconditionFailed {
        class: String,
        rule_index: usize,
        rule_title: Option<String>,
        slot: String,
        failure: SlotConditionFailure,
    },
    /// A rule whose precondition holds and none of whose postcondition
    /// alternatives the record satisfies.
    RuleAlternativesFailed {
        class: String,
        rule_index: usize,
        rule_title: Option<String>,
    },
    /// A typed reference to an id no record in the set defines.
    DanglingReference(crate::diagnostics::DanglingInstanceRef),
    /// A field the record's class never declared.
    UndeclaredField(crate::instances::UndeclaredField),
    /// The data matched none of the schema's `tree_root` classes, or more
    /// than one equally.
    NoRootMatched { candidates: Vec<String> },
    /// A record whose bare values could not expand against their base.
    ExpansionGap(crate::instances::ExpansionGap),
    /// More distinct values at a counted slot than the nearest bound allows.
    CountBoundExceeded(crate::diagnostics::CountBoundExceeded),
    /// An identifier used by more than one record.
    DuplicateIdentifier { id: String },
    /// A collection entry that loaded nothing.
    UnusableCollectionEntry(crate::instances::UnusableCollectionEntry),
    /// Records authored inline at a slot the schema declares as references.
    UndeclaredInlining(crate::instances::UndeclaredInlining),
    /// The dataset container's id is also a record's id.
    RootIdCollidesWithRecord { id: String },
    /// The data is not a mapping, so it cannot be a `tree_root` container.
    DataNotAMapping,
}

impl ViolationKind {
    /// The failed rule's label ([`rule_label`](crate::rules::rule_label)),
    /// for a rule failure.
    pub fn rule_label(&self) -> Option<String> {
        match self {
            Self::RulePostconditionFailed {
                rule_index,
                rule_title,
                ..
            }
            | Self::RuleAlternativesFailed {
                rule_index,
                rule_title,
                ..
            } => Some(crate::rules::rule_label_of(
                rule_title.as_deref(),
                *rule_index,
            )),
            _ => None,
        }
    }

    /// The kind a program matches on, one of [`kind::ALL`]. It names the
    /// check and stays the same when a variant here is renamed.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::RequiredSlotAbsent { .. } => kind::REQUIRED_SLOT_ABSENT,
            Self::FewerValuesThanMinimum { .. } => kind::FEWER_VALUES_THAN_MINIMUM,
            Self::MoreValuesThanMaximum { .. } => kind::MORE_VALUES_THAN_MAXIMUM,
            Self::DesignatorNamesAnotherClass { .. } => kind::DESIGNATOR_NAMES_ANOTHER_CLASS,
            Self::DesignatorNotAString { .. } => kind::DESIGNATOR_NOT_A_STRING,
            Self::InvalidPattern { .. } => kind::INVALID_PATTERN,
            Self::ObjectNamesNoClassRange { .. } => kind::OBJECT_NAMES_NO_CLASS_RANGE,
            Self::ValueShapeOutsideRange { .. } => kind::VALUE_SHAPE_OUTSIDE_RANGE,
            Self::ValueNotAList { .. } => kind::VALUE_NOT_A_LIST,
            Self::ReferenceOutsideRange { .. } => kind::REFERENCE_OUTSIDE_RANGE,
            Self::ReferenceOutsideUnion { .. } => kind::REFERENCE_OUTSIDE_UNION,
            Self::ScalarKindOutsideRange { .. } => kind::SCALAR_KIND_OUTSIDE_RANGE,
            Self::ValueOutsideUnion { .. } => kind::VALUE_OUTSIDE_UNION,
            Self::NotAPermissibleValue { .. } => kind::NOT_A_PERMISSIBLE_VALUE,
            Self::PatternMismatch { .. } => kind::PATTERN_MISMATCH,
            Self::BelowMinimum { .. } => kind::BELOW_MINIMUM,
            Self::AboveMaximum { .. } => kind::ABOVE_MAXIMUM,
            Self::NotNumericUnderBound { .. } => kind::NOT_NUMERIC_UNDER_BOUND,
            Self::OutsideSpecializedSlot { .. } => kind::OUTSIDE_SPECIALIZED_SLOT,
            Self::RulePostconditionFailed { .. } => kind::RULE_POSTCONDITION_FAILED,
            Self::RuleAlternativesFailed { .. } => kind::RULE_ALTERNATIVES_FAILED,
            Self::DanglingReference(_) => kind::DANGLING_REFERENCE,
            Self::UndeclaredField(_) => kind::UNDECLARED_FIELD,
            Self::NoRootMatched { .. } => kind::NO_ROOT_MATCHED,
            Self::ExpansionGap(_) => kind::EXPANSION_GAP,
            Self::CountBoundExceeded(_) => kind::COUNT_BOUND_EXCEEDED,
            Self::DuplicateIdentifier { .. } => kind::DUPLICATE_IDENTIFIER,
            Self::UnusableCollectionEntry(_) => kind::UNUSABLE_COLLECTION_ENTRY,
            Self::UndeclaredInlining(_) => kind::UNDECLARED_INLINING,
            Self::RootIdCollidesWithRecord { .. } => kind::ROOT_ID_COLLIDES_WITH_RECORD,
            Self::DataNotAMapping => kind::DATA_NOT_A_MAPPING,
        }
    }

    /// What is wrong, as a ready-to-print clause.
    pub fn detail(&self) -> String {
        match self {
            Self::RequiredSlotAbsent { class, slot } => {
                format!("required slot `{slot}` (class `{class}`) is absent")
            }
            Self::FewerValuesThanMinimum {
                class,
                slot,
                count,
                minimum,
            } => format!(
                "slot `{slot}` (class `{class}`) has {count} value(s), fewer than its minimum of {minimum}"
            ),
            Self::MoreValuesThanMaximum {
                class,
                slot,
                count,
                maximum,
            } => format!(
                "slot `{slot}` (class `{class}`) has {count} value(s), exceeding its maximum of {maximum}"
            ),
            Self::DesignatorNamesAnotherClass { class, slot, value } => format!(
                "type designator `{slot}` value `{value}` does not name the record's class `{class}`"
            ),
            Self::DesignatorNotAString { class, slot } => format!(
                "type designator `{slot}` (class `{class}`) has a non-string value; a designator names a class"
            ),
            Self::InvalidPattern {
                class,
                slot,
                pattern,
                of_type,
            } => format!(
                "slot `{slot}` (class `{class}`) has an invalid pattern `{pattern}`{}",
                of_type_phrase(of_type)
            ),
            Self::ObjectNamesNoClassRange {
                class,
                slot,
                ranges,
            } => format!(
                "slot `{slot}` (class `{class}`) has an object whose fields name no one of its \
                 class ranges `{}`; give it a field that only the intended one declares",
                ranges.join(" or ")
            ),
            Self::ValueNotAList { class, slot } => format!(
                "multivalued slot `{slot}` (class `{class}`) holds one value, not a list; write \
                 it as a list, even of one entry"
            ),
            Self::ValueShapeOutsideRange {
                class,
                slot,
                shape,
                ranges,
            } => format!(
                "slot `{slot}` (class `{class}`) has {} value, which isn't valid for its range `{}`",
                shape.strip_suffix(" value").unwrap_or(shape),
                if ranges.is_empty() {
                    "?".to_string()
                } else {
                    ranges.join(" or ")
                }
            ),
            Self::ReferenceOutsideRange {
                class,
                slot,
                target,
                actual,
                range,
            } => format!(
                "slot `{slot}` (class `{class}`) references `{target}`, a `{actual}`, which is not a `{range}`"
            ),
            Self::ReferenceOutsideUnion {
                class,
                slot,
                target,
                actual,
                ranges,
            } => format!(
                "slot `{slot}` (class `{class}`) references `{target}`, a `{actual}`, which is none of `{}`",
                ranges.join("`, `")
            ),
            Self::ValueOutsideUnion {
                class,
                slot,
                value,
                branches,
            } => format!(
                "slot `{slot}` (class `{class}`) value `{}` meets none of its `any_of` branches: {}",
                scalar_to_display(value),
                branches.join(", ")
            ),
            Self::ScalarKindOutsideRange {
                class,
                slot,
                value,
                ranges,
                primitives,
            } => {
                let shown = scalar_to_display(value);
                let kind = crate::primitives::scalar_kind_phrase(value);
                let expected = match (ranges.as_slice(), primitives.as_slice()) {
                    ([range], [primitive]) => format!(
                        "the slot's range `{range}` expects {}",
                        with_article(primitive)
                    ),
                    _ => format!(
                        "none of the slot's ranges `{}` permit it",
                        ranges.join("`, `")
                    ),
                };
                format!("slot `{slot}` (class `{class}`) value `{shown}` is {kind}, but {expected}")
            }
            Self::NotAPermissibleValue {
                class,
                slot,
                value,
                enum_name,
            } => format!(
                "slot `{slot}` (class `{class}`) value `{}` is not a permissible value of enum `{enum_name}`",
                scalar_to_display(value)
            ),
            Self::PatternMismatch {
                class,
                slot,
                value,
                pattern,
                of_type,
            } => format!(
                "slot `{slot}` (class `{class}`) value `{value}` does not match pattern `{pattern}`{}",
                of_type_phrase(of_type)
            ),
            Self::BelowMinimum {
                class,
                slot,
                value,
                minimum,
                of_type,
            } => format!(
                "slot `{slot}` (class `{class}`) value {value} is below {} minimum of {minimum}",
                named_type(of_type).map_or_else(|| "its".to_string(), |t| format!("{t}'s"))
            ),
            Self::AboveMaximum {
                class,
                slot,
                value,
                maximum,
                of_type,
            } => format!(
                "slot `{slot}` (class `{class}`) value {value} is above {} maximum of {maximum}",
                named_type(of_type).map_or_else(|| "its".to_string(), |t| format!("{t}'s"))
            ),
            Self::NotNumericUnderBound {
                class,
                slot,
                value,
                of_type,
            } => format!(
                "slot `{slot}` (class `{class}`) value `{}` is not numeric, but {} declares a numeric bound",
                scalar_to_display(value),
                named_type(of_type).unwrap_or_else(|| "the slot".to_string())
            ),
            Self::OutsideSpecializedSlot {
                class,
                slot,
                value,
                parent,
            } => format!(
                "slot `{slot}` (class `{class}`) value `{}` is not among the values of \
                 `{parent}`, which `{slot}` specializes",
                value_display(value)
            ),
            Self::RulePostconditionFailed {
                class,
                rule_index,
                rule_title,
                slot,
                failure,
            } => format!(
                "rule `{}` (class `{class}`) applies, but slot `{slot}` {}",
                crate::rules::rule_label_of(rule_title.as_deref(), *rule_index),
                failure.detail()
            ),
            Self::RuleAlternativesFailed {
                class,
                rule_index,
                rule_title,
            } => format!(
                "rule `{}` (class `{class}`) applies, but the record satisfies none of its \
                 postcondition alternatives",
                crate::rules::rule_label_of(rule_title.as_deref(), *rule_index)
            ),
            Self::DanglingReference(d) => d.detail(),
            Self::CountBoundExceeded(e) => e.detail(),
            Self::UndeclaredField(u) => match u.key_kind {
                Some(crate::instances::KeyKind::Quotable) => format!(
                    "field key `{}` (class `{}`) is not a string; its value is dropped — \
                     quote the key",
                    u.field, u.class
                ),
                Some(crate::instances::KeyKind::Unquotable) => format!(
                    "a field key on class `{}` is {}, not a string; its value is dropped — \
                     only string keys can name fields",
                    u.class, u.field
                ),
                None => format!(
                    "field `{}` is not declared by class `{}`; it renders and emits as an \
                     undeclared property",
                    u.field, u.class
                ),
            },
            Self::NoRootMatched { candidates } => format!(
                "the data conforms to none of this schema's `tree_root` classes, or to \
                 more than one equally: {}. Name the collections of exactly one of them \
                 so the dataset can be read.",
                candidates.join(", ")
            ),
            Self::ExpansionGap(g) => match &g.kind {
                crate::instances::ExpansionGapKind::UnusableBase(reason) => match &g.supplied_by {
                    Some(who) => format!(
                        "slot `{}` expands against `{}`, but the containing record `{who}` \
                         supplies {reason} there; the bare values were read as authored",
                        g.slot, g.base_slot
                    ),
                    None => format!(
                        "slot `{}` expands against `{}`, but this record supplies {reason} there; \
                         its bare values were read as authored",
                        g.slot, g.base_slot
                    ),
                },
                crate::instances::ExpansionGapKind::InlineRecord => format!(
                    "slot `{}` declares its values expand into an external namespace (against \
                     `{}`), but this record authors an inline record there",
                    g.slot, g.base_slot
                ),
            },
            Self::DuplicateIdentifier { id } => {
                format!("identifier `{id}` is used by more than one record")
            }
            Self::UnusableCollectionEntry(u) => {
                let place = match &u.record {
                    Some(record) => format!("record `{record}` slot `{}`", u.slot),
                    None => format!("container slot `{}`", u.slot),
                };
                match &u.key {
                    Some(key) => format!("{place} entry `{key}` {}", u.reason),
                    None => format!("a {place} entry {}", u.reason),
                }
            }
            Self::UndeclaredInlining(u) => format!(
                "slot `{}` declares references to `{}` ({}), but {} record{} authored inline \
                 there; {}, or author the id{} and define the record{} in {} own collection",
                u.slot,
                u.ranges.join("`, `"),
                if u.inlined == Some(false) {
                    "`inlined: false`"
                } else {
                    "neither `inlined` nor `inlined_as_list`"
                },
                u.count,
                if u.count == 1 { " is" } else { "s are" },
                if u.multivalued {
                    "declare `inlined_as_list: true` for a list of records or `inlined: true` \
                     for a dict keyed by id"
                } else {
                    "declare `inlined: true`"
                },
                if u.count == 1 { "" } else { "s" },
                if u.count == 1 { "" } else { "s" },
                if u.count == 1 { "its" } else { "their" },
            ),
            Self::RootIdCollidesWithRecord { id } => format!(
                "the dataset container's id `{id}` is already a record's id; no container \
                 is emitted and key-scoped records mint unscoped until the collision is \
                 resolved"
            ),
            Self::DataNotAMapping => {
                "instance data must be a mapping (a tree_root container object)".to_string()
            }
        }
    }
}

/// Why a rule's slot condition failed on a record's values, rendered by
/// [`SlotConditionFailure::detail`] to follow "slot `x` …". Variants may be
/// added as conditions are; match with a wildcard arm.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum SlotConditionFailure {
    /// The condition requires a value and the slot has none.
    RequiredAbsent,
    /// `value_presence: PRESENT` and the slot has no value.
    MustBePresent,
    /// `value_presence: ABSENT` and the slot has a value.
    MustBeAbsent,
    /// Fewer values than the condition's minimum cardinality.
    FewerThanMinimum { count: usize, minimum: u32 },
    /// More values than the condition's maximum cardinality.
    MoreThanMaximum { count: usize, maximum: u32 },
    /// None of the condition's `any_of` alternatives holds.
    NoAlternativeSatisfied,
    /// No value equals the condition's `equals_string`.
    NotEqualString {
        expected: String,
        values: Vec<InstanceValue>,
    },
    /// No value equals the condition's `equals_number`.
    NotEqualNumber {
        expected: f64,
        values: Vec<InstanceValue>,
    },
    /// A non-numeric value where the condition declares a bound.
    NotNumeric { value: ScalarValue },
    /// A value below the condition's minimum.
    BelowMinimum { value: f64, minimum: f64 },
    /// A value above the condition's maximum.
    AboveMaximum { value: f64, maximum: f64 },
    /// A string the condition's pattern does not match.
    PatternMismatch { value: String, pattern: String },
    /// The condition's pattern is not a valid regular expression.
    InvalidPattern { pattern: String },
}

impl SlotConditionFailure {
    /// The failure as a clause following "slot `x` ".
    pub fn detail(&self) -> String {
        match self {
            Self::RequiredAbsent => "is required but absent".to_string(),
            Self::MustBePresent => "must have a value but is absent".to_string(),
            Self::MustBeAbsent => "must be absent but has a value".to_string(),
            Self::FewerThanMinimum { count, minimum } => {
                format!("has {count} value(s), fewer than the required minimum of {minimum}")
            }
            Self::MoreThanMaximum { count, maximum } => {
                format!("has {count} value(s), more than the permitted maximum of {maximum}")
            }
            Self::NoAlternativeSatisfied => {
                "satisfies none of the permitted alternatives".to_string()
            }
            Self::NotEqualString { expected, values } => {
                equals_failure(values, &format!("`{expected}`"))
            }
            Self::NotEqualNumber { expected, values } => {
                equals_failure(values, &expected.to_string())
            }
            Self::NotNumeric { value } => format!(
                "value `{}` is not numeric, but a bound is required",
                scalar_to_display(value)
            ),
            Self::BelowMinimum { value, minimum } => {
                format!("value {value} is below the required minimum of {minimum}")
            }
            Self::AboveMaximum { value, maximum } => {
                format!("value {value} is above the required maximum of {maximum}")
            }
            Self::PatternMismatch { value, pattern } => {
                format!("value `{value}` does not match required pattern `{pattern}`")
            }
            Self::InvalidPattern { pattern } => {
                format!("is constrained by an invalid pattern `{pattern}`")
            }
        }
    }
}

/// Validate an already-read [`InstanceSet`] against `schema`, returning every
/// violation (empty when the data conforms). This is the **format-agnostic
/// core** (ADR-008): it consumes the instance model, so any reader's
/// `InstanceSet` — LinkML data today, OWL individuals or JSON later — validates
/// through it. Deterministic: violations are ordered by record (the set is
/// sorted by id), then by slot, then the reference-integrity violations.
pub fn validate_instances(schema: &SchemaDefinition, set: &InstanceSet) -> Vec<Violation> {
    let mut out = Vec::new();
    // Each record's class, for resolving what a reference actually points at.
    let class_of: std::collections::BTreeMap<&str, &str> = set
        .instances
        .iter()
        .filter_map(|i| i.types.first().map(|t| (i.id.as_str(), t.as_str())))
        .collect();

    // Slot resolution depends on the class, not the record — resolve each
    // class that appears in the set once, however many records instantiate it.
    let mut resolved_by_class: std::collections::BTreeMap<&str, _> =
        std::collections::BTreeMap::new();
    for inst in set.checked_records() {
        if let Some(class_name) = inst.types.first()
            && let Some(class) = schema.classes.get(class_name)
        {
            resolved_by_class
                .entry(class_name.as_str())
                .or_insert_with(|| resolve_effective_slots_with_provenance(class, schema));
        }
    }

    // What each slot asks of a value, built once per class and slot.
    let checks_by_class: std::collections::BTreeMap<
        &str,
        std::collections::BTreeMap<&str, SlotCheck<'_>>,
    > = resolved_by_class
        .iter()
        .map(|(class, resolved)| {
            let checks = resolved
                .iter()
                .map(|(slot, rs)| (slot.as_str(), SlotCheck::of(&rs.definition, schema)))
                .collect();
            (*class, checks)
        })
        .collect();

    for inst in set.checked_records() {
        // A record's class is the collection slot's range that produced it.
        let Some(class_name) = inst.types.first() else {
            continue;
        };
        let Some(class) = schema.classes.get(class_name) else {
            continue;
        };
        let resolved = &resolved_by_class[class_name.as_str()];
        let checks = &checks_by_class[class_name.as_str()];
        for (slot_name, rs) in resolved {
            let slot = &rs.definition;
            // The ranges a value is read under: a union's several targets,
            // or the one range that binds.
            let ranges = rs.effective_ranges();
            let card = effective_cardinality(slot);
            let authored = inst.slot_values.iter().find(|sv| &sv.slot == slot_name);
            let count = authored.map_or(0, |sv| sv.values.len());
            let mut push = |kind: ViolationKind| {
                out.push(Violation {
                    record: inst.id.clone(),
                    kind,
                })
            };
            let here = || (class_name.clone(), slot_name.clone());

            if count == 0 {
                if card.required {
                    let (class, slot) = here();
                    push(ViolationKind::RequiredSlotAbsent { class, slot });
                }
                // No values to size-check.
                continue;
            }
            // One value where a list belongs stands for the slot's whole
            // value, so it is that finding alone and nothing to count.
            if let Some(sv) = authored
                && sv
                    .values
                    .contains(&InstanceValue::Unexpected(ValueShape::NotAList))
            {
                let (class, slot) = here();
                push(ViolationKind::ValueNotAList { class, slot });
                continue;
            }
            if let Some(minimum) = card.min
                && (count as u32) < minimum
            {
                let (class, slot) = here();
                push(ViolationKind::FewerValuesThanMinimum {
                    class,
                    slot,
                    count,
                    minimum,
                });
            }
            if let Some(maximum) = card.max
                && (count as u32) > maximum
            {
                let (class, slot) = here();
                push(ViolationKind::MoreValuesThanMaximum {
                    class,
                    slot,
                    count,
                    maximum,
                });
            }

            // A type designator's authored value must name the record's
            // own class — by name, IRI, or CURIE, the same matching that
            // chose the class at load. Anything else emits a graph whose
            // `rdf:type` and designator contradict each other.
            if slot.designates_type
                && let Some(sv) = authored
            {
                for value in &sv.values {
                    match value {
                        InstanceValue::Scalar(ScalarValue::String(authored)) => {
                            let named = crate::linkml_resolve::class_named_by(
                                schema,
                                &[class_name],
                                authored,
                            );
                            if !matches!(named, crate::linkml_resolve::ClassMatch::One(_)) {
                                let (class, slot) = here();
                                push(ViolationKind::DesignatorNamesAnotherClass {
                                    class,
                                    slot,
                                    value: authored.clone(),
                                });
                            }
                        }
                        // A null, a number, an object: none names a class.
                        InstanceValue::Scalar(_) | InstanceValue::Unexpected(_) => {
                            let (class, slot) = here();
                            push(ViolationKind::DesignatorNotAString { class, slot });
                        }
                        InstanceValue::Reference { .. } => {}
                    }
                }
            }

            // Per-value constraints: enum membership, numeric bounds, pattern.
            let check = &checks[slot_name.as_str()];
            let has_bound = check.facets.minimum.is_some() || check.facets.maximum.is_some();
            // An invalid regex in the schema is reported here rather than
            // crashing the validator.
            for stated in &check.invalid_patterns {
                let (class, slot) = here();
                push(ViolationKind::InvalidPattern {
                    class,
                    slot,
                    pattern: stated.value.to_string(),
                    of_type: stated.of_type.map(str::to_string),
                });
            }
            for value in authored.map(|sv| sv.values.as_slice()).unwrap_or_default() {
                let scalar = match value {
                    InstanceValue::Scalar(s) => s,
                    // A value the reader couldn't fit to the slot's range kind
                    // (an object where a scalar is declared, or a non-reference
                    // scalar where a class is) — a range-kind mismatch.
                    InstanceValue::Unexpected(shape) => {
                        // An unusable entry's own finding names the fix,
                        // and a designator's check reports its value: one
                        // problem yields one report.
                        if *shape == ValueShape::UnusableEntry || slot.designates_type {
                            continue;
                        }
                        let (class, slot) = here();
                        // An object at a union of classes is the right shape
                        // — what failed is that its fields name no single
                        // member — so saying the kind is invalid would send
                        // the author looking in the wrong place.
                        if *shape == ValueShape::Object
                            && ranges.iter().any(|r| schema.classes.contains_key(r))
                        {
                            push(ViolationKind::ObjectNamesNoClassRange {
                                class,
                                slot,
                                ranges: ranges.to_vec(),
                            });
                            continue;
                        }
                        push(ViolationKind::ValueShapeOutsideRange {
                            class,
                            slot,
                            shape: shape.to_string(),
                            ranges: ranges.to_vec(),
                        });
                        continue;
                    }
                    // Existence is the integrity pass's job; what this checks
                    // is whether the target's class is the slot's class range,
                    // as the property shape's `sh:class` asks, whether the
                    // value citing it is the kind its identifier is, and
                    // whether a branch of the union beside it is met
                    // ([`UnionCheck::reference_violation`]). A reference
                    // arises only where the binding range, if any, is a
                    // class. A target that names no record is skipped, and
                    // each check only where the one before it passed, so one
                    // problem yields one report.
                    InstanceValue::Reference {
                        target, written, ..
                    } => {
                        let Some(actual) = class_of.get(target.as_str()) else {
                            continue;
                        };
                        let citation = citation(target, *written);
                        if let Some((range, _)) = check.binding
                            && !crate::linkml_resolve::record_is_a(schema, actual, range)
                        {
                            let (class, slot) = here();
                            push(ViolationKind::ReferenceOutsideRange {
                                class,
                                slot,
                                target: target.clone(),
                                actual: (*actual).to_string(),
                                range: range.to_string(),
                            });
                        } else if let Some((_, admits @ Admits::Kind(_))) = &check.binding
                            && *written != ValueShape::Object
                            && !admits.admits_kind(&citation)
                        {
                            let (class, slot) = here();
                            push(ViolationKind::ValueShapeOutsideRange {
                                class,
                                slot,
                                shape: written.to_string(),
                                ranges: ranges.to_vec(),
                            });
                        } else if let Some(union) = &check.union
                            && let Some(violation) = union.reference_violation(
                                target, actual, &citation, *written, schema, here,
                            )
                        {
                            push(violation);
                        }
                        continue;
                    }
                };
                // Scalar kind vs the binding range, as LinkML's validator
                // reads it: a string range rejects `42`, an enum a number,
                // and a class any scalar but its identifier's kind.
                if let Some((range, admits)) = &check.binding
                    && !admits.admits_kind(scalar)
                {
                    let (class, slot) = here();
                    push(ViolationKind::ScalarKindOutsideRange {
                        class,
                        slot,
                        value: scalar.clone(),
                        ranges: vec![range.to_string()],
                        primitives: admits.primitive().into_iter().map(String::from).collect(),
                    });
                    // A wrong-kinded value can't be meaningfully pattern- or
                    // bounds-checked; one problem yields one report.
                    continue;
                }
                if let Some(union) = &check.union
                    && let Some(violation) = union.violation(scalar, here)
                {
                    push(violation);
                    continue;
                }
                if let Some((enum_name, Admits::Enum(enum_def))) = &check.binding
                    && !enum_permits(enum_def, scalar)
                {
                    let (class, slot) = here();
                    push(ViolationKind::NotAPermissibleValue {
                        class,
                        slot,
                        value: scalar.clone(),
                        enum_name: enum_name.to_string(),
                    });
                }
                // Pattern: partial match (unanchored `find`), matching the
                // semantics panschema's SHACL `sh:pattern` and Postgres `~`
                // projections use.
                if let (Some(re), Some(stated)) = (&check.regex, check.facets.pattern)
                    && let ScalarValue::String(s) = scalar
                    && !re.is_match(s)
                {
                    let (class, slot) = here();
                    push(ViolationKind::PatternMismatch {
                        class,
                        slot,
                        value: s.clone(),
                        pattern: stated.value.to_string(),
                        of_type: stated.of_type.map(str::to_string),
                    });
                }
                if has_bound {
                    match numeric(scalar) {
                        Some(n) => {
                            let (minimum, maximum) = check.facets.bounds();
                            let (below, above) = outside_value_range(minimum, maximum, n);
                            if let Some(minimum) = below {
                                let (class, slot) = here();
                                push(ViolationKind::BelowMinimum {
                                    class,
                                    slot,
                                    value: n,
                                    minimum,
                                    of_type: stated_by(check.facets.minimum),
                                });
                            }
                            if let Some(maximum) = above {
                                let (class, slot) = here();
                                push(ViolationKind::AboveMaximum {
                                    class,
                                    slot,
                                    value: n,
                                    maximum,
                                    of_type: stated_by(check.facets.maximum),
                                });
                            }
                        }
                        // Beside a union a bound reads as JSON Schema's
                        // does: it applies to a number and passes the rest.
                        None if check.union.is_some() => {}
                        None => {
                            let (class, slot) = here();
                            push(ViolationKind::NotNumericUnderBound {
                                class,
                                slot,
                                value: scalar.clone(),
                                of_type: stated_by(check.facets.minimum.or(check.facets.maximum)),
                            });
                        }
                    }
                }
            }

            // Slot-level `is_a` states a subset: every value here must also
            // be a value of the parent slot on this record. No reasoner runs
            // on this path — without the check, citing a value outside the
            // parent set silently widens the parent instead of erroring.
            // Values compare as typed values, not display strings, so a
            // reference and a same-spelled literal stay distinct. An
            // `Unexpected` child value is the range-kind report's problem;
            // a repeated outside value is reported once.
            if let Some(parent_name) = rs.definition.is_a.as_deref()
                && resolved.contains_key(parent_name)
            {
                let parent_values = slot_values(inst, parent_name);
                let mut reported: Vec<&InstanceValue> = Vec::new();
                for value in slot_values(inst, slot_name) {
                    if matches!(value, InstanceValue::Unexpected(_))
                        || parent_values.iter().any(|p| values_match(p, value))
                        || reported.iter().any(|r| values_match(r, value))
                    {
                        continue;
                    }
                    reported.push(value);
                    let (class, slot) = here();
                    push(ViolationKind::OutsideSpecializedSlot {
                        class,
                        slot,
                        value: value.clone(),
                        parent: parent_name.to_string(),
                    });
                }
            }
        }

        // Conditional constraints: a rule whose precondition holds imposes its
        // postcondition on this record. Rules are read off the class directly,
        // as every other projection of `rules` does.
        for (i, rule) in class.rules.iter().enumerate() {
            let applies = rule
                .preconditions
                .as_ref()
                .is_none_or(|pre| conditions_hold(pre, inst));
            if !applies {
                continue;
            }
            let Some(post) = &rule.postconditions else {
                continue;
            };
            for (slot_name, cond) in &post.slot_conditions {
                let values = slot_values(inst, slot_name);
                if let Some(failure) = slot_condition_failure(cond, values) {
                    out.push(Violation {
                        record: inst.id.clone(),
                        kind: ViolationKind::RulePostconditionFailed {
                            class: class_name.clone(),
                            rule_index: i,
                            rule_title: rule.title.clone(),
                            slot: slot_name.clone(),
                            failure,
                        },
                    });
                }
            }
            if !post.any_of.is_empty() && !post.any_of.iter().any(|alt| conditions_hold(alt, inst))
            {
                out.push(Violation {
                    record: inst.id.clone(),
                    kind: ViolationKind::RuleAlternativesFailed {
                        class: class_name.clone(),
                        rule_index: i,
                        rule_title: rule.title.clone(),
                    },
                });
            }
        }
    }

    // Cross-record reference integrity: a typed reference to an id no record
    // in the set defines.
    for d in crate::diagnostics::dangling_instance_references(set) {
        out.push(Violation {
            record: d.referrer.clone(),
            kind: ViolationKind::DanglingReference(d),
        });
    }

    // A field the class never declared. Not dropped by the reader — it renders
    // and emits as a property minted in the schema's own namespace — so an
    // unreported one lets a typo invent an ontology term.
    for u in &set.undeclared_fields {
        out.push(Violation {
            record: u.record.clone(),
            kind: ViolationKind::UndeclaredField(u.clone()),
        });
    }

    // A dataset read against no root yielded nothing, and "nothing" is
    // indistinguishable from "conforms" unless it is said out loud.
    if let Some(candidates) = &set.root_candidates {
        out.push(Violation {
            record: DATASET.to_string(),
            kind: ViolationKind::NoRootMatched {
                candidates: candidates.clone(),
            },
        });
    }

    // A record that could not expand its bare values: the base slot the
    // schema's `expand_against` declaration names supplied nothing
    // usable, so the values were read as authored.
    for g in &set.expansion_gaps {
        out.push(Violation {
            record: g.record.clone(),
            kind: ViolationKind::ExpansionGap(g.clone()),
        });
    }

    let bounds = crate::diagnostics::count_bound_bindings(schema);
    for e in crate::diagnostics::count_bounds_exceeded(schema, set, &bounds) {
        out.push(Violation {
            record: e.record.clone(),
            kind: ViolationKind::CountBoundExceeded(e),
        });
    }

    // Identifier uniqueness: an id claimed by more than one record.
    for id in &set.duplicate_ids {
        out.push(Violation {
            record: id.clone(),
            kind: ViolationKind::DuplicateIdentifier { id: id.clone() },
        });
    }

    // Records authored inline where the schema declares references: the
    // reader built them, so the dataset reads; the reference implementation
    // rejects the shape, so the gate says so.
    for u in &set.undeclared_inlinings {
        out.push(Violation {
            record: u.record.clone().unwrap_or_else(|| DATASET.to_string()),
            kind: ViolationKind::UndeclaredInlining(u.clone()),
        });
    }

    for u in &set.unusable_collection_entries {
        out.push(Violation {
            record: u
                .record
                .clone()
                .or_else(|| u.key.clone())
                .unwrap_or_else(|| u.slot.clone()),
            kind: ViolationKind::UnusableCollectionEntry(u.clone()),
        });
    }

    if let Some(id) = &set.root_collision {
        out.push(Violation {
            record: id.clone(),
            kind: ViolationKind::RootIdCollidesWithRecord { id: id.clone() },
        });
    }

    out
}

/// Why [`validate_record`] could not check a record.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    #[error("the schema declares no class `{0}`")]
    UnknownClass(String),
    #[error("a `{class}` record must be a mapping")]
    NotAMapping { class: String },
    #[error("the record could not be read as data")]
    Unserializable(#[source] serde_json::Error),
}

/// Check one record of `class`, and the records inlined in it, against the
/// schema as loaded, as [`validate_instances`] checks a record in a dataset.
///
/// What lives outside the record is not checked: a reference against the
/// record it names, and what a record holding this one would state (the
/// base an `expand_against` slot's bare values join, a `bounds_count_of`
/// bound). A base no class that can hold the record carries is missing,
/// not unknown, and reported.
///
/// The record is read as the JSON `serde_json` writes for it, so a struct
/// gets the findings its JSON would: a number or boolean map key is its
/// text, and a float JSON cannot hold (an infinity or a NaN) is null, so
/// absent. A record with no JSON form (a map with a `None` key) is
/// [`RecordError::Unserializable`].
///
/// ```
/// use panschema_model::findings::{Finding, kind};
/// use panschema_model::import_resolve::load_schema;
/// use panschema_model::validate::validate_record;
/// use panschema_model::yaml_reader::YamlReader;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let dir = tempfile::tempdir()?;
/// let path = dir.path().join("shop.yaml");
/// std::fs::write(
///     &path,
///     "
/// id: https://example.org/shop
/// name: shop
/// classes:
///   Order:
///     attributes:
///       id: {identifier: true}
///       status: {range: string}
///       shipped_on: {range: date}
///     rules:
///       - title: a shipped order has a date
///         preconditions: {slot_conditions: {status: {equals_string: shipped}}}
///         postconditions: {slot_conditions: {shipped_on: {required: true}}}
/// ",
/// )?;
/// let schema = load_schema(&path, &YamlReader::new())?.schema;
///
/// let body = serde_json::json!({"id": "o1", "status": "shipped"});
/// let violations = validate_record(&schema, "Order", &body)?;
///
/// assert_eq!(violations.len(), 1);
/// assert_eq!(violations[0].kind(), kind::RULE_POSTCONDITION_FAILED);
/// assert_eq!(
///     violations[0].kind.rule_label().as_deref(),
///     Some("a shipped order has a date")
/// );
/// # Ok(())
/// # }
/// ```
pub fn validate_record(
    schema: &SchemaDefinition,
    class: &str,
    record: &impl serde::Serialize,
) -> Result<Vec<Violation>, RecordError> {
    if !schema.classes.contains_key(class) {
        return Err(RecordError::UnknownClass(class.to_string()));
    }
    let value = yaml_from_json(serde_json::to_value(record).map_err(RecordError::Unserializable)?);
    if value.as_mapping().is_none() {
        return Err(RecordError::NotAMapping {
            class: class.to_string(),
        });
    }
    let set = InstanceSet::from_record(schema, class, &value);
    let mut violations = validate_instances(schema, &set);
    violations.retain(|v| !matches!(v.kind, ViolationKind::DanglingReference(_)));
    Ok(violations)
}

/// The data tree a JSON value is, a number as `serde_json` reads its text:
/// an integer too large for 64 bits is a float.
/// (`serde_json` writes a float JSON cannot hold, an infinity or a NaN, as
/// null, so such a value reads as absent.)
fn yaml_from_json(value: serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(b),
        serde_json::Value::Number(n) => n
            .as_u64()
            .map(serde_norway::Number::from)
            .or_else(|| n.as_i64().map(serde_norway::Number::from))
            .or_else(|| n.as_f64().map(serde_norway::Number::from))
            .map_or_else(|| Value::String(n.to_string()), Value::Number),
        serde_json::Value::String(text) => Value::String(text),
        serde_json::Value::Array(items) => {
            Value::Sequence(items.into_iter().map(yaml_from_json).collect())
        }
        serde_json::Value::Object(map) => Value::Mapping(
            map.into_iter()
                .map(|(k, v)| (Value::String(k), yaml_from_json(v)))
                .collect(),
        ),
    }
}

/// Read a LinkML instance-data tree into the instance model and validate it —
/// the per-format adapter over [`validate_instances`] (ADR-008). A data file
/// that isn't a container mapping is a single structural violation rather than
/// a panic; anything well-formed becomes an [`InstanceSet`] and validates
/// through the format-agnostic core.
pub fn validate_instance_data(schema: &SchemaDefinition, data: &Value) -> Vec<Violation> {
    match instance_set_for(schema, data) {
        Ok(set) => validate_instances(schema, &set),
        Err(v) => vec![*v],
    }
}

/// The set `validate_instance_data` checks, or the violation that stops the
/// data being loadable at all. Callers that want to report on more than
/// violations — cross-graph references, say — take this and validate the set
/// themselves rather than building it twice.
pub fn instance_set_for(
    schema: &SchemaDefinition,
    data: &Value,
) -> Result<InstanceSet, Box<Violation>> {
    if data.as_mapping().is_none() {
        return Err(Box::new(Violation {
            record: DATASET.to_string(),
            kind: ViolationKind::DataNotAMapping,
        }));
    }
    Ok(InstanceSet::from_linkml_data(schema, data))
}

/// A record's values for `slot`, or an empty slice when it has none.
fn slot_values<'a>(inst: &'a crate::instances::Instance, slot: &str) -> &'a [InstanceValue] {
    inst.slot_values
        .iter()
        .find(|sv| sv.slot == slot)
        .map(|sv| sv.values.as_slice())
        .unwrap_or_default()
}

/// Whether a rule condition holds for a record: every entry in its
/// `slot_conditions` must hold, and — when present — at least one `any_of`
/// alternative must too.
fn conditions_hold(cond: &RuleConditions, inst: &crate::instances::Instance) -> bool {
    if !cond.any_of.is_empty() && !cond.any_of.iter().any(|alt| conditions_hold(alt, inst)) {
        return false;
    }
    cond.slot_conditions
        .iter()
        .all(|(slot, sc)| slot_condition_failure(sc, slot_values(inst, slot)).is_none())
}

/// Why `cond` does not hold for a slot's `values`, phrased as a clause that
/// completes "slot `x` …", or `None` when it holds.
///
/// One function serves both halves of a rule: a precondition only asks
/// whether this is `None`, while a postcondition turns the reason into the
/// violation's text. A condition's `range` is a type assertion rather than a
/// value test and is not evaluated here — the slot's own declared range is
/// already checked for every record.
fn slot_condition_failure(
    cond: &SlotCondition,
    values: &[InstanceValue],
) -> Option<SlotConditionFailure> {
    if cond.required && values.is_empty() {
        return Some(SlotConditionFailure::RequiredAbsent);
    }
    match cond.value_presence {
        Some(ValuePresence::Present) if values.is_empty() => {
            return Some(SlotConditionFailure::MustBePresent);
        }
        Some(ValuePresence::Absent) if !values.is_empty() => {
            return Some(SlotConditionFailure::MustBeAbsent);
        }
        _ => {}
    }
    if let Some(minimum) = cond.minimum_cardinality
        && (values.len() as u32) < minimum
    {
        return Some(SlotConditionFailure::FewerThanMinimum {
            count: values.len(),
            minimum,
        });
    }
    if let Some(maximum) = cond.maximum_cardinality
        && (values.len() as u32) > maximum
    {
        return Some(SlotConditionFailure::MoreThanMaximum {
            count: values.len(),
            maximum,
        });
    }
    if !cond.any_of.is_empty()
        && !cond
            .any_of
            .iter()
            .any(|alt| slot_condition_failure(alt, values).is_none())
    {
        return Some(SlotConditionFailure::NoAlternativeSatisfied);
    }
    // Equals conditions are membership tests — at least one value equals,
    // matching the `sh:hasValue` the SHACL projection emits for the same
    // condition; an empty or reference-only value set never satisfies one.
    if let Some(want) = &cond.equals_string
        && !values
            .iter()
            .any(|v| matches!(v, InstanceValue::Scalar(s) if scalar_display_eq(s, want)))
    {
        return Some(SlotConditionFailure::NotEqualString {
            expected: want.clone(),
            values: values.to_vec(),
        });
    }
    if let Some(want) = cond.equals_number
        && !values
            .iter()
            .any(|v| numeric_value(v).is_some_and(|n| n == want || (n.is_nan() && want.is_nan())))
    {
        return Some(SlotConditionFailure::NotEqualNumber {
            expected: want,
            values: values.to_vec(),
        });
    }
    for value in values {
        let InstanceValue::Scalar(scalar) = value else {
            continue;
        };
        if cond.minimum_value.is_some() || cond.maximum_value.is_some() {
            let Some(n) = numeric(scalar) else {
                return Some(SlotConditionFailure::NotNumeric {
                    value: scalar.clone(),
                });
            };
            let (below, above) = outside_value_range(cond.minimum_value, cond.maximum_value, n);
            if let Some(min) = below {
                return Some(SlotConditionFailure::BelowMinimum {
                    value: n,
                    minimum: min,
                });
            }
            if let Some(max) = above {
                return Some(SlotConditionFailure::AboveMaximum {
                    value: n,
                    maximum: max,
                });
            }
        }
        if let Some(p) = &cond.pattern {
            match Regex::new(p) {
                Ok(re) => {
                    if let ScalarValue::String(text) = scalar
                        && !re.is_match(text)
                    {
                        return Some(SlotConditionFailure::PatternMismatch {
                            value: text.clone(),
                            pattern: p.clone(),
                        });
                    }
                }
                Err(_) => {
                    return Some(SlotConditionFailure::InvalidPattern { pattern: p.clone() });
                }
            }
        }
    }
    None
}

/// Whether `scalar`'s string form is one of the enum's permissible values —
/// matched against either the value key or its `text`; an open
/// enum permits any.
fn enum_permits(enum_def: &EnumDefinition, scalar: &ScalarValue) -> bool {
    enum_def.is_open()
        || crate::rules::permitted_value_key(enum_def, &scalar_to_display(scalar)).is_some()
}

use crate::primitives::kind_matches;

use crate::primitives::with_article;

/// Whether two values denote the same thing, with the same number
/// semantics the kind check applies: `5` and `5.0` are one value, and a
/// NaN matches a NaN (containment is about which values are present, not
/// IEEE comparison). Everything else compares as its typed self, so a
/// reference and a same-spelled literal stay distinct.
fn values_match(a: &InstanceValue, b: &InstanceValue) -> bool {
    if a == b {
        return true;
    }
    match (numeric_value(a), numeric_value(b)) {
        (Some(x), Some(y)) => x == y || (x.is_nan() && y.is_nan()),
        _ => false,
    }
}

/// The numeric reading of a value, when it has one.
fn numeric_value(value: &InstanceValue) -> Option<f64> {
    match value {
        InstanceValue::Scalar(s) => numeric(s),
        InstanceValue::Reference { .. } | InstanceValue::Unexpected(_) => None,
    }
}

// Display only: values compare through `values_match`, so kinds stay
// distinct even when displays collide.
pub(crate) use crate::instances::value_display;

/// The failure message for an unmet equals condition, phrased by how many
/// values the slot held — references and other non-scalars count and
/// display, so a populated slot is never reported as having no value.
/// `want` arrives pre-formatted (backticked for a string, bare for a
/// number).
fn equals_failure(values: &[InstanceValue], want: &str) -> String {
    match values {
        [] => format!("has no value, but must equal {want}"),
        [one] => format!("is `{}`, but must equal {want}", value_display(one)),
        many => format!("none of its {} values equals {want}", many.len()),
    }
}

/// Whether a scalar's display form equals `want`, without allocating for
/// the dominant string case.
fn scalar_display_eq(scalar: &ScalarValue, want: &str) -> bool {
    match scalar {
        ScalarValue::String(text) => text == want,
        other => scalar_to_display(other) == want,
    }
}

/// The bounds `n` breaks: the `minimum` it falls below and the `maximum`
/// it rises above, each inclusive.
pub(crate) fn outside_value_range(
    minimum: Option<f64>,
    maximum: Option<f64>,
    n: f64,
) -> (Option<f64>, Option<f64>) {
    (minimum.filter(|&m| n < m), maximum.filter(|&m| n > m))
}

/// ``type `T` `` for the type that states a facet, where a type does.
fn named_type(of_type: &Option<String>) -> Option<String> {
    of_type.as_ref().map(|of_type| format!("type `{of_type}`"))
}

/// The type that states `bound`, where a type does.
fn stated_by(bound: Option<StatedBound<'_>>) -> Option<String> {
    bound.and_then(|bound| bound.of_type).map(str::to_string)
}

/// ` of type `T`` where a type states the pattern a slot reads, else
/// nothing.
fn of_type_phrase(of_type: &Option<String>) -> String {
    named_type(of_type)
        .map(|named| format!(" of {named}"))
        .unwrap_or_default()
}

/// The numeric value of a scalar for bound-checking, or `None` for a
/// non-numeric scalar (a string/bool where a bound was declared).
fn numeric(scalar: &ScalarValue) -> Option<f64> {
    match scalar {
        ScalarValue::Integer(i) => Some(*i as f64),
        ScalarValue::Float(f) => Some(*f),
        ScalarValue::String(_) | ScalarValue::Boolean(_) => None,
    }
}

/// The value citing `target` as the data wrote it: a number as the
/// integer, anything else as the string; a record inlined there is read
/// as its identifier.
fn citation(target: &str, written: ValueShape) -> ScalarValue {
    let number = (written == ValueShape::Number)
        .then(|| {
            target
                .parse()
                .map(ScalarValue::Integer)
                .or_else(|_| target.parse().map(ScalarValue::Float))
                .ok()
        })
        .flatten();
    number.unwrap_or_else(|| ScalarValue::String(target.to_string()))
}

/// What a slot asks of each scalar value, read once per class and slot.
struct SlotCheck<'s> {
    /// The range a value must meet and what it admits: the slot's own,
    /// beside any union, which binds as well unless it is the default range.
    binding: Option<(&'s str, Admits<'s>)>,
    /// The facets the slot's values meet
    /// ([`slot_facets`](crate::linkml_resolve::slot_facets)).
    facets: StatedFacets<'s>,
    /// The facets' pattern, compiled; `None` where there is none or it does
    /// not compile.
    regex: Option<Regex>,
    union: Option<UnionCheck<'s>>,
    /// Every pattern the slot and its branches state that does not compile.
    invalid_patterns: Vec<StatedPattern<'s>>,
}

impl<'s> SlotCheck<'s> {
    fn of(slot: &'s crate::linkml::SlotDefinition, schema: &'s SchemaDefinition) -> Self {
        let binding = crate::linkml_resolve::binding_range(slot, schema)
            .map(|range| (range, Admits::of(range, schema)));
        let facets = crate::linkml_resolve::slot_facets(slot, schema);
        let regex = facets
            .pattern
            .and_then(|stated| Regex::new(stated.value).ok());
        let union = UnionCheck::of(slot, schema);
        let mut invalid_patterns: Vec<StatedPattern<'_>> = facets
            .pattern
            .filter(|_| regex.is_none())
            .into_iter()
            .collect();
        if let Some(union) = &union {
            union.invalid_patterns(&mut invalid_patterns);
        }
        Self {
            binding,
            facets,
            regex,
            union,
            invalid_patterns,
        }
    }
}

/// A slot's `any_of` as LinkML's validator reads it: a value meets the
/// union when one branch accepts it, which means the branch's range admits
/// it, it meets the branch's facets, and one of the branch's own `any_of`
/// accepts it when the branch has one.
struct UnionCheck<'s> {
    branches: Vec<UnionBranch<'s>>,
}

struct UnionBranch<'s> {
    range: Option<&'s str>,
    admits: Admits<'s>,
    /// The branch's facets, less a pattern that does not compile, which
    /// is reported once as the schema's fault ([`UnionCheck::invalid_patterns`]).
    facets: ValueFacets,
    invalid_pattern: Option<StatedPattern<'s>>,
    within: UnionCheck<'s>,
    description: String,
}

/// What a branch's range admits of a scalar.
enum Admits<'s> {
    /// No range, or one that resolves to nothing to check against: an
    /// unresolvable name is the dangling diagnostic's, never a typing guess.
    Anything,
    /// A value of the primitive's kind: a primitive range, or a class
    /// cited by an identifier of that primitive.
    Kind(&'static str),
    /// A string the enum permits.
    Enum(&'s crate::linkml::EnumDefinition),
    /// No scalar: a class with no identifier to cite it by.
    Nothing,
}

impl<'s> UnionCheck<'s> {
    /// `None` for a slot with no `any_of`.
    fn of(slot: &'s crate::linkml::SlotDefinition, schema: &'s SchemaDefinition) -> Option<Self> {
        (!slot.any_of.is_empty()).then(|| Self::over(&slot.any_of, schema))
    }

    fn over(branches: &'s [crate::linkml::SlotDefinition], schema: &'s SchemaDefinition) -> Self {
        Self {
            branches: branches
                .iter()
                .map(|branch| UnionBranch::of(branch, schema))
                .collect(),
        }
    }

    /// What `scalar` breaks: no branch admits its kind, or one does and no
    /// branch accepts it once the facets apply. `here` names the record's
    /// class and slot.
    fn violation(
        &self,
        scalar: &ScalarValue,
        here: impl FnOnce() -> (String, String),
    ) -> Option<ViolationKind> {
        if self.accepts(scalar) {
            return None;
        }
        let (class, slot) = here();
        Some(if self.admits_kind(scalar) {
            ViolationKind::ValueOutsideUnion {
                class,
                slot,
                value: scalar.clone(),
                branches: self
                    .branches
                    .iter()
                    .map(|b| b.description.clone())
                    .collect(),
            }
        } else {
            let mut leaves = Vec::new();
            self.leaves(&mut leaves);
            ViolationKind::ScalarKindOutsideRange {
                class,
                slot,
                value: scalar.clone(),
                ranges: leaves
                    .iter()
                    .filter_map(|b| b.range.map(str::to_string))
                    .collect(),
                primitives: leaves
                    .iter()
                    .filter_map(|b| b.admits.primitive().map(String::from))
                    .collect(),
            }
        })
    }

    /// The branches that name a range, a branch's own `any_of` after it.
    fn leaves<'a>(&'a self, into: &mut Vec<&'a UnionBranch<'s>>) {
        for branch in &self.branches {
            if branch.range.is_some() {
                into.push(branch);
            }
            branch.within.leaves(into);
        }
    }

    /// The branch patterns that do not compile, a branch's own `any_of`'s
    /// after its own.
    fn invalid_patterns(&self, into: &mut Vec<StatedPattern<'s>>) {
        for branch in &self.branches {
            if let Some(pattern) = branch.invalid_pattern
                && !into.contains(&pattern)
            {
                into.push(pattern);
            }
            branch.within.invalid_patterns(into);
        }
    }

    /// Whether some branch's range admits `scalar`'s kind, whatever its
    /// facets and enum values say.
    fn admits_kind(&self, scalar: &ScalarValue) -> bool {
        self.branches.is_empty()
            || self.branches.iter().any(|branch| {
                branch.admits.admits_kind(scalar) && branch.within.admits_kind(scalar)
            })
    }

    fn accepts(&self, scalar: &ScalarValue) -> bool {
        self.branches.is_empty() || self.branches.iter().any(|branch| branch.accepts(scalar))
    }

    /// What a reference to `target`, a record of `actual`, breaks: a class
    /// branch is met by the record's class, as its `sh:class` member asks,
    /// and by a `citation` of the kind its identifier is, where it names
    /// one, unless the record was `written` inline, as at a single class
    /// range; any other branch is met by the `citation`, as
    /// LinkML's validator reads it. A record whose class fits a branch,
    /// cited by a value of the wrong kind, is that value's report. A
    /// miss is outside the union where a branch names a class, and is the
    /// citing value's own report otherwise.
    fn reference_violation(
        &self,
        target: &str,
        actual: &str,
        citation: &ScalarValue,
        written: ValueShape,
        schema: &SchemaDefinition,
        here: impl FnOnce() -> (String, String),
    ) -> Option<ViolationKind> {
        let class_of = |branch: &UnionBranch<'s>| {
            branch
                .range
                .filter(|range| schema.classes.contains_key(*range))
        };
        let mut class_fits = false;
        let met = self.branches.iter().any(|branch| match class_of(branch) {
            Some(class) => {
                let fits = crate::linkml_resolve::record_is_a(schema, actual, class);
                class_fits |= fits;
                fits && (written == ValueShape::Object
                    || !matches!(branch.admits, Admits::Kind(_))
                    || branch.admits.admits_kind(citation))
            }
            None => branch.accepts(citation),
        });
        if met {
            return None;
        }
        let ranges = || {
            self.branches
                .iter()
                .filter_map(|branch| branch.range.map(str::to_string))
                .collect()
        };
        if class_fits {
            let (class, slot) = here();
            return Some(ViolationKind::ValueShapeOutsideRange {
                class,
                slot,
                shape: written.to_string(),
                ranges: ranges(),
            });
        }
        if !self
            .branches
            .iter()
            .any(|branch| class_of(branch).is_some())
        {
            return self.violation(citation, here);
        }
        let (class, slot) = here();
        Some(ViolationKind::ReferenceOutsideUnion {
            class,
            slot,
            target: target.to_string(),
            actual: actual.to_string(),
            ranges: ranges(),
        })
    }
}

impl<'s> UnionBranch<'s> {
    /// Whether `scalar` meets the branch: its range, facets, and own union.
    fn accepts(&self, scalar: &ScalarValue) -> bool {
        self.admits.permits(scalar) && self.facets.meets(scalar) && self.within.accepts(scalar)
    }

    fn of(branch: &'s crate::linkml::SlotDefinition, schema: &'s SchemaDefinition) -> Self {
        // The default range beside the branch's own union binds nothing,
        // as at a slot; its type's facets still apply.
        let range = crate::linkml_resolve::binding_range(branch, schema);
        let within = UnionCheck::over(&branch.any_of, schema);
        let mut parts: Vec<String> = range.map(|r| format!("`{r}`")).into_iter().collect();
        let stated = crate::linkml_resolve::branch_facets(branch, schema);
        if let Some(min) = stated.minimum {
            parts.push(format!("from {}", min.value));
        }
        if let Some(max) = stated.maximum {
            parts.push(format!("to {}", max.value));
        }
        if let Some(pattern) = stated.pattern {
            parts.push(format!("matching `{}`", pattern.value));
        }
        if !within.branches.is_empty() {
            let inner: Vec<_> = within
                .branches
                .iter()
                .map(|b| b.description.as_str())
                .collect();
            parts.push(format!("one of ({})", inner.join(", ")));
        }
        let mut facets = ValueFacets::from(stated);
        let invalid_pattern = stated.pattern.filter(|_| facets.drop_invalid_pattern());
        Self {
            range,
            admits: range.map_or(Admits::Anything, |range| Admits::of(range, schema)),
            facets,
            invalid_pattern,
            within,
            description: if parts.is_empty() {
                "any value".to_string()
            } else {
                parts.join(" ")
            },
        }
    }
}

impl<'s> Admits<'s> {
    fn of(range: &'s str, schema: &'s SchemaDefinition) -> Self {
        if let Some(enum_def) = schema.enums.get(range) {
            return Self::Enum(enum_def);
        }
        let Some(class) = schema.classes.get(range) else {
            return crate::primitives::effective_primitive(schema, range)
                .map_or(Self::Anything, Self::Kind);
        };
        // A class is cited by its identifier, as LinkML's validator reads a
        // string there: whether it names a record is the reference check's.
        match crate::linkml_resolve::cited_by_range(class, schema) {
            None => Self::Nothing,
            Some(cited) => crate::primitives::effective_primitive(schema, &cited)
                .map_or(Self::Anything, Self::Kind),
        }
    }

    /// The primitive kind the range demands, where it demands one.
    fn primitive(&self) -> Option<&'static str> {
        match self {
            Self::Kind(primitive) => Some(primitive),
            Self::Enum(_) => Some("string"),
            Self::Anything | Self::Nothing => None,
        }
    }

    /// Whether the range admits `scalar`'s kind, whatever an enum permits.
    fn admits_kind(&self, scalar: &ScalarValue) -> bool {
        match self {
            Self::Anything => true,
            Self::Nothing => false,
            Self::Kind(_) | Self::Enum(_) => self
                .primitive()
                .is_some_and(|primitive| kind_matches(primitive, scalar)),
        }
    }

    /// Whether the range admits `scalar`: its kind, and for an enum one of
    /// its values.
    fn permits(&self, scalar: &ScalarValue) -> bool {
        self.admits_kind(scalar)
            && match self {
                Self::Enum(enum_def) => enum_permits(enum_def, scalar),
                _ => true,
            }
    }
}

/// A slot's `pattern` and value bounds, read once to check many values.
#[derive(Debug, Clone)]
pub struct ValueFacets {
    minimum: Option<f64>,
    maximum: Option<f64>,
    /// `Some(None)` is a pattern that does not compile.
    pattern: Option<Option<Regex>>,
}

impl ValueFacets {
    /// The facets a value at a union branch meets
    /// ([`branch_facets`](crate::linkml_resolve::branch_facets)).
    pub fn of(branch: &crate::linkml::SlotDefinition, schema: &SchemaDefinition) -> Self {
        Self::from(crate::linkml_resolve::branch_facets(branch, schema))
    }

    /// Leave out a pattern that does not compile, saying whether there was
    /// one: a caller that reports the schema's fault checks the rest.
    pub(crate) fn drop_invalid_pattern(&mut self) -> bool {
        let invalid = matches!(self.pattern, Some(None));
        if invalid {
            self.pattern = None;
        }
        invalid
    }

    /// Whether `scalar` meets the facets: a pattern applies to a string
    /// and a bound to a number, and a value of the other kind meets it.
    /// Nothing meets a pattern that does not compile.
    pub fn meets(&self, scalar: &ScalarValue) -> bool {
        let in_bounds = numeric(scalar)
            .is_none_or(|n| outside_value_range(self.minimum, self.maximum, n) == (None, None));
        let matches = match (&self.pattern, scalar) {
            (Some(pattern), ScalarValue::String(text)) => {
                pattern.as_ref().is_some_and(|re| re.is_match(text))
            }
            _ => true,
        };
        in_bounds && matches
    }
}

impl From<StatedFacets<'_>> for ValueFacets {
    fn from(stated: StatedFacets<'_>) -> Self {
        let (minimum, maximum) = stated.bounds();
        Self {
            minimum,
            maximum,
            pattern: stated.pattern.map(|stated| Regex::new(stated.value).ok()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::linkml::{ClassDefinition, SlotDefinition};

    const SCHEMA: &str = "\
name: WineCatalog
default_range: string
classes:
  WineCatalog:
    tree_root: true
    attributes:
      wines:
        range: Wine
        multivalued: true
        inlined_as_list: true
      wineries:
        range: Winery
        multivalued: true
        inlined_as_list: true
  Wine:
    attributes:
      id:
        identifier: true
      name:
        required: true
      produced_by:
        range: Winery
  Winery:
    attributes:
      id:
        identifier: true
      name:
        required: true
";

    fn schema() -> SchemaDefinition {
        let mut schema: SchemaDefinition = serde_norway::from_str(SCHEMA).expect("parse schema");
        // Mirror the load path: `default_range` is materialized before any
        // consumer sees the schema.
        crate::linkml_resolve::materialize_default_range(&mut schema);
        schema
    }

    fn data(yaml: &str) -> Value {
        serde_norway::from_str(yaml).expect("parse data")
    }

    #[test]
    fn a_type_designator_must_name_the_records_class() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "\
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
        inlined_as_list: true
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
",
        )
        .expect("parse schema");

        // Agreeing designators — the bare name and the CURIE form — are
        // clean; a value naming no class of the record's is a violation
        // that names both sides, and a non-string value can name nothing.
        let data: serde_norway::Value = serde_norway::from_str(
            "\
id: zoo
pets:
  - {id: d1, kind: Dog, bark: loud}
  - {id: d2, kind: ex:Dog}
  - {id: a1, kind: Hamster}
  - {id: a2, kind: 42}
  - {id: a3, kind: null}
",
        )
        .expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        let designator_faults: Vec<&Violation> = violations
            .iter()
            .filter(|v| {
                matches!(
                    v.kind,
                    ViolationKind::DesignatorNamesAnotherClass { .. }
                        | ViolationKind::DesignatorNotAString { .. }
                )
            })
            .collect();
        assert!(
            !designator_faults
                .iter()
                .any(|v| v.record == "d1" || v.record == "d2"),
            "an agreeing designator, spelled as name or CURIE, is clean; got: {designator_faults:?}"
        );
        assert!(
            designator_faults.iter().any(|v| v.record == "a1"
                && matches!(
                    &v.kind,
                    ViolationKind::DesignatorNamesAnotherClass { class, value, .. }
                        if class == "Animal" && value == "Hamster"
                )),
            "a value naming no class of the record's is reported with both sides; got: {designator_faults:?}"
        );
        assert!(
            designator_faults.iter().any(|v| v.record == "a2"
                && matches!(v.kind, ViolationKind::DesignatorNotAString { .. })),
            "a non-string designator value is reported; got: {designator_faults:?}"
        );
        // LinkML refuses a designator set to null, unlike any other slot
        // set to null (`conformance/probe_null_values.py`).
        assert_eq!(
            violations
                .iter()
                .filter(|v| v.record == "a3")
                .map(Finding::kind)
                .collect::<Vec<_>>(),
            vec![kind::DESIGNATOR_NOT_A_STRING],
            "a designator set to null names no class"
        );
    }

    #[test]
    fn an_ambiguous_union_mapping_says_the_fields_name_no_member() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "name: s\nclasses:\n  Root:\n    tree_root: true\n    attributes:\n      id:\n        identifier: true\n      related:\n        any_of:\n          - range: Shelf\n          - range: Crate\n  Shelf:\n    attributes:\n      id:\n        identifier: true\n      held:\n        range: string\n  Crate:\n    attributes:\n      id:\n        identifier: true\n      weight:\n        range: integer\n",
        )
        .expect("parse schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: r1\nrelated: {id: a1}\n").expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations
                .iter()
                .any(|v| matches!(v.kind, ViolationKind::ObjectNamesNoClassRange { .. })),
            "the report must point at the fields, not call an object invalid for a class range; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_container_id_collision_names_its_consequence() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "name: s\nclasses:\n  Root:\n    tree_root: true\n    attributes:\n      id:\n        identifier: true\n      items:\n        range: Item\n        multivalued: true\n        inlined_as_list: true\n  Item:\n    attributes:\n      id:\n        identifier: true\n",
        )
        .expect("parse schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: x1\nitems:\n  - {id: x1}\n").expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations
                .iter()
                .any(|v| matches!(v.kind, ViolationKind::RootIdCollidesWithRecord { .. })),
            "the degraded state is stated, not just the duplicate id; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    /// The float family follows number semantics: an integer is a valid
    /// float/double/decimal, exactly as the projected JSON Schema accepts
    /// it — the native validator and the emitted contract must agree.
    #[test]
    fn an_integer_at_a_float_slot_conforms() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "name: s\nclasses:\n  Item:\n    tree_root: true\n    attributes:\n      id:\n        identifier: true\n      ratio:\n        range: float\n",
        )
        .expect("parse schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: x1\nratio: 3\n").expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.is_empty(),
            "an integer is a valid number; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    /// An explicit scalar range is enforced the same way the default is —
    /// a string slot rejects an integer whichever way it was typed.
    #[test]
    fn an_integer_at_an_explicitly_string_slot_is_a_violation() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "name: s\nclasses:\n  Item:\n    tree_root: true\n    attributes:\n      id:\n        identifier: true\n        range: string\n      question:\n        range: string\n",
        )
        .expect("parse schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: x1\nquestion: 42\n").expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations
                .iter()
                .any(|v| matches!(&v.kind, ViolationKind::ScalarKindOutsideRange { slot, .. } if slot == "question")),
            "explicit ranges are typed too; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    /// An integral float satisfies an `integer` range — `5.0` denotes the
    /// integer five, exactly as the projected JSON Schema's `type: integer`
    /// accepts it; only a fractional value is wrong-kinded.
    #[test]
    fn an_integral_float_at_an_integer_slot_conforms() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "name: s\nclasses:\n  Item:\n    tree_root: true\n    attributes:\n      id:\n        identifier: true\n      count:\n        range: integer\n",
        )
        .expect("parse schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: x1\ncount: 5.0\n").expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.is_empty(),
            "5.0 denotes an integer; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );

        let data: serde_norway::Value =
            serde_norway::from_str("id: x1\ncount: 5.5\n").expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.iter().any(|v| matches!(&v.kind, ViolationKind::ScalarKindOutsideRange { slot, .. } if slot == "count")),
            "a fractional value at an integer slot is a violation; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    const UNIONS: &str = "
name: u
id: https://example.org/u
default_range: string
enums:
  Grade: {permissible_values: {good: {}}}
  Mood: {permissible_values: {calm: {}}}
  Level: {permissible_values: {'1': {}, '2': {}}}
slots:
  ranged: {range: integer}
  unioned: {any_of: [{range: integer}, {range: string}]}
  filled: {}
  narrowed: {any_of: [{range: integer}, {range: string}]}
classes:
  Crate:
    attributes:
      id: {identifier: true}
  Bin:
    attributes:
      id: {identifier: true, any_of: [{range: integer}]}
  Parcel:
    attributes:
      bounded:
        any_of:
          - {range: integer, minimum_value: 1, maximum_value: 9}
          - {range: string, pattern: '^x'}
      shaped: {any_of: [{pattern: '^a'}, {pattern: '^b'}]}
      nested:
        any_of:
          - any_of: [{range: integer, maximum_value: 9}, {range: date}]
          - {range: boolean}
      mixed: {any_of: [{range: Crate}, {range: integer}, {range: Grade}]}
      graded: {any_of: [{range: Grade}, {range: Mood}]}
      capped: {maximum_value: 100, any_of: [{range: integer}, {range: string}]}
      clamped: {maximum_value: 100, any_of: [{range: integer, maximum_value: 9}]}
      coded: {any_of: [{range: string, pattern: '^(x'}]}
      recoded: {pattern: '^(x', any_of: [{range: string, pattern: '^(x'}]}
      level: {range: Level}
      leveled: {any_of: [{range: Level}, {range: integer, minimum_value: 10}]}
      where: {any_of: [{range: Bin}, {range: boolean}]}
      boxed: {range: Crate, any_of: [{range: integer}, {range: string}]}
  Narrow:
    slots: [ranged, unioned, filled, narrowed]
    slot_usage:
      ranged: {any_of: [{range: boolean}, {range: string}]}
      unioned: {range: string}
      filled: {any_of: [{range: integer}, {range: boolean}]}
      narrowed: {range: integer}
";

    fn unions() -> SchemaDefinition {
        let mut schema: SchemaDefinition = serde_norway::from_str(UNIONS).expect("parse schema");
        crate::linkml_resolve::materialize_default_range(&mut schema);
        schema
    }

    /// The verdicts `conformance/probe_property_shapes.py` records from
    /// LinkML's validator, one value at a union slot each.
    #[test]
    fn a_value_at_a_union_meets_verify_exactly_where_linkml_accepts_it() {
        let unions = unions();
        let load = |yaml: &str| {
            let mut schema: SchemaDefinition = serde_norway::from_str(yaml).expect("parse schema");
            crate::linkml_resolve::materialize_default_range(&mut schema);
            schema
        };
        let defaulted = load(
            "
name: d
id: https://example.org/d
default_range: integer
classes:
  Thing:
    attributes:
      restated: {range: integer, any_of: [{range: boolean}, {range: string}]}
      stated: {range: string, any_of: [{range: boolean}, {range: integer}]}
",
        );
        let mut wrong = Vec::new();
        for (schema, class, slot, value, valid) in [
            (&unions, "Parcel", "bounded", "5", true),
            (&unions, "Parcel", "bounded", "50", false),
            (&unions, "Parcel", "bounded", "x1", true),
            (&unions, "Parcel", "bounded", "y1", false),
            (&unions, "Parcel", "shaped", "a1", true),
            (&unions, "Parcel", "shaped", "c3", false),
            (&unions, "Parcel", "nested", "5", true),
            (&unions, "Parcel", "nested", "50", false),
            (&unions, "Parcel", "nested", "'2024-01-02'", true),
            (&unions, "Parcel", "nested", "true", true),
            (&unions, "Parcel", "nested", "4.5", false),
            // LinkML rejects it: `verify` checks a date's kind and not its
            // lexical form, at a branch as at any slot.
            (&unions, "Parcel", "nested", "abc", true),
            (&unions, "Parcel", "mixed", "c9", true),
            (&unions, "Parcel", "mixed", "4.5", false),
            (&unions, "Parcel", "mixed", "true", false),
            (&unions, "Parcel", "mixed", "good", true),
            (&unions, "Parcel", "capped", "abc", true),
            (&unions, "Parcel", "capped", "500", false),
            (&unions, "Parcel", "level", "2", false),
            (&unions, "Parcel", "level", "'2'", true),
            (&unions, "Parcel", "leveled", "2", false),
            (&unions, "Parcel", "leveled", "'2'", true),
            (&unions, "Parcel", "leveled", "12", true),
            // A class is cited by a string: LinkML reads the identifier's
            // own `any_of` no deeper than its range.
            (&unions, "Parcel", "where", "42", false),
            (&unions, "Parcel", "where", "b1", true),
            (&unions, "Parcel", "boxed", "42", false),
            (&unions, "Parcel", "boxed", "c1", true),
            (&unions, "Narrow", "ranged", "4", false),
            (&unions, "Narrow", "ranged", "abc", false),
            (&unions, "Narrow", "unioned", "4", true),
            (&unions, "Narrow", "filled", "4", true),
            (&unions, "Narrow", "filled", "abc", false),
            (&unions, "Narrow", "narrowed", "4", true),
            (&unions, "Narrow", "narrowed", "abc", false),
            (&defaulted, "Thing", "restated", "4", false),
            (&defaulted, "Thing", "restated", "abc", true),
            (&defaulted, "Thing", "stated", "4", false),
            (&defaulted, "Thing", "stated", "abc", false),
        ] {
            let found = validate_record(schema, class, &data(&format!("{slot}: {value}")))
                .expect("the class is declared");
            if found.is_empty() != valid {
                wrong.push(format!(
                    "{class}.{slot} = {value}: {:?}",
                    found.iter().map(|v| v.to_string()).collect::<Vec<_>>()
                ));
            }
        }
        assert!(
            wrong.is_empty(),
            "verify takes a union value exactly where LinkML's validator does; wrong:\n{}",
            wrong.join("\n")
        );
    }

    #[test]
    fn a_value_outside_a_union_is_reported_once_naming_the_branches_it_missed() {
        let unions = unions();
        let text = |s: &str| ScalarValue::String(s.to_string());
        let outside = |slot: &str, value: ScalarValue, branches: &[&str]| {
            vec![ViolationKind::ValueOutsideUnion {
                class: "Parcel".to_string(),
                slot: slot.to_string(),
                value,
                branches: branches.iter().map(|b| b.to_string()).collect(),
            }]
        };
        for (record, expected) in [
            (
                "bounded: 50",
                outside(
                    "bounded",
                    ScalarValue::Integer(50),
                    &["`integer` from 1 to 9", "`string` matching `^x`"],
                ),
            ),
            (
                "nested: 50",
                outside(
                    "nested",
                    ScalarValue::Integer(50),
                    &["one of (`integer` to 9, `date`)", "`boolean`"],
                ),
            ),
            (
                "shaped: c3",
                outside("shaped", text("c3"), &["matching `^a`", "matching `^b`"]),
            ),
            (
                "graded: bogus",
                outside("graded", text("bogus"), &["`Grade`", "`Mood`"]),
            ),
            // The slot's own bound fails too; one problem yields one report.
            (
                "clamped: 500",
                outside("clamped", ScalarValue::Integer(500), &["`integer` to 9"]),
            ),
            (
                "leveled: 2",
                outside(
                    "leveled",
                    ScalarValue::Integer(2),
                    &["`Level`", "`integer` from 10"],
                ),
            ),
            (
                "level: 2",
                vec![ViolationKind::ScalarKindOutsideRange {
                    class: "Parcel".to_string(),
                    slot: "level".to_string(),
                    value: ScalarValue::Integer(2),
                    ranges: vec!["Level".to_string()],
                    primitives: vec!["string".to_string()],
                }],
            ),
            (
                "boxed: 42",
                vec![ViolationKind::ValueShapeOutsideRange {
                    class: "Parcel".to_string(),
                    slot: "boxed".to_string(),
                    shape: "a number".to_string(),
                    ranges: vec!["Crate".to_string()],
                }],
            ),
            (
                "nested: 4.5",
                vec![ViolationKind::ScalarKindOutsideRange {
                    class: "Parcel".to_string(),
                    slot: "nested".to_string(),
                    value: ScalarValue::Float(4.5),
                    ranges: ["integer", "date", "boolean"].map(String::from).to_vec(),
                    primitives: ["integer", "date", "boolean"].map(String::from).to_vec(),
                }],
            ),
            (
                "coded: x1",
                vec![ViolationKind::InvalidPattern {
                    class: "Parcel".to_string(),
                    slot: "coded".to_string(),
                    pattern: "^(x".to_string(),
                    of_type: None,
                }],
            ),
            (
                "recoded: x1",
                vec![ViolationKind::InvalidPattern {
                    class: "Parcel".to_string(),
                    slot: "recoded".to_string(),
                    pattern: "^(x".to_string(),
                    of_type: None,
                }],
            ),
        ] {
            let found =
                validate_record(&unions, "Parcel", &data(record)).expect("the class is declared");
            assert_eq!(
                found.into_iter().map(|v| v.kind).collect::<Vec<_>>(),
                expected,
                "{record}: a value whose kind a branch admits is outside the union, one no branch \
                 admits is the wrong kind, and a branch pattern that does not compile is the \
                 schema's fault"
            );
        }
    }

    /// A union of scalar ranges is kind-checked against every branch: a
    /// value no branch permits is a violation, matching the `anyOf` the
    /// projected JSON Schema emits for the same slot.
    #[test]
    fn a_wrong_kinded_value_at_a_scalar_union_is_a_violation() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "name: s\nclasses:\n  Item:\n    tree_root: true\n    attributes:\n      id:\n        identifier: true\n      flag:\n        any_of:\n          - range: integer\n          - range: boolean\n",
        )
        .expect("parse schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: x1\nflag: hello\n").expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.iter().any(|v| {
                let s = v.to_string();
                s.contains("flag") && s.contains("integer") && s.contains("boolean")
            }),
            "no branch permits a string, and the report names the branches; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );

        let data: serde_norway::Value =
            serde_norway::from_str("id: x1\nflag: true\n").expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.is_empty(),
            "a value one branch permits conforms; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    /// The kind-mismatch report is grammatical for every primitive: the
    /// expected range takes its own indefinite article.
    #[test]
    fn the_kind_report_gives_the_expected_primitive_its_article() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "name: s\nclasses:\n  Item:\n    tree_root: true\n    attributes:\n      id:\n        identifier: true\n      count:\n        range: integer\n",
        )
        .expect("parse schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: x1\ncount: hello\n").expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations
                .iter()
                .any(|v| v.detail().contains("expects an integer")),
            "\"an integer\", not \"a integer\"; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_type_s_nearest_base_decides_its_kind_and_its_uri_does_not() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "name: s\nprefixes:\n  ex: https://example.org/s/\ntypes:\n  \
             Spelled: {uri: 'xsd:integer', base: str}\n  Counted: {uri: 'ex:Counted', base: int}\n  \
             Uriless: {uri: 'xsd:integer'}\n  Odd: {uri: 'ex:Odd', base: Nonsense}\n  \
             Respelled: {typeof: integer, base: str}\n  Flag: {uri: 'ex:Flag', base: bool}\n\
             classes:\n  Item:\n    tree_root: true\n    attributes:\n      id:\n        \
             identifier: true\n      spelled: {range: Spelled}\n      counted: {range: Counted}\n      \
             uriless: {range: Uriless}\n      odd: {range: Odd}\n      \
             respelled: {range: Respelled}\n      flag: {range: Flag}\n",
        )
        .expect("parse schema");
        let kind_violations = |data: &str| {
            let data: serde_norway::Value = serde_norway::from_str(data).expect("parse data");
            let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
            let mut slots: Vec<String> = validate_instances(&schema, &set)
                .into_iter()
                .filter_map(|v| match v.kind {
                    ViolationKind::ScalarKindOutsideRange { slot, .. } => Some(slot),
                    _ => None,
                })
                .collect();
            slots.sort();
            slots
        };
        assert_eq!(
            kind_violations(
                "id: x1\nspelled: abc\ncounted: 7\nuriless: abc\nodd: abc\nrespelled: abc\nflag: true\n"
            ),
            Vec::<String>::new(),
            "each value has the kind its type's nearest base names, or a string's where it names none"
        );
        assert_eq!(
            kind_violations(
                "id: x1\nspelled: 7\ncounted: '7'\nuriless: 7\nodd: 7\nrespelled: 7\nflag: abc\n"
            ),
            ["counted", "flag", "odd", "respelled", "spelled", "uriless"],
            "a value of another kind is outside each range"
        );
    }

    /// A string value at a bounded string-kinded slot (a `date` with a
    /// numeric bound) reports the impossible bound rather than panicking
    /// or conforming — the bound is the schema's mistake to surface.
    #[test]
    fn a_bounded_non_numeric_slot_reports_the_impossible_bound() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "name: s\ntypes:\n  Recent: {typeof: date, maximum_value: 5}\nclasses:\n  Item:\n    tree_root: true\n    attributes:\n      id:\n        identifier: true\n      when:\n        range: date\n        minimum_value: 5\n      recent:\n        range: Recent\n",
        )
        .expect("parse schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: x1\nwhen: 2024-01-01\nrecent: 2024-01-01\n")
                .expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        let mut reported: Vec<_> = violations
            .iter()
            .filter_map(|v| match &v.kind {
                ViolationKind::NotNumericUnderBound { slot, of_type, .. } => {
                    Some((slot.as_str(), of_type.as_deref(), v.to_string()))
                }
                _ => None,
            })
            .collect();
        reported.sort();
        assert_eq!(
            reported
                .iter()
                .map(|(slot, of_type, _)| (*slot, *of_type))
                .collect::<Vec<_>>(),
            [("recent", Some("Recent")), ("when", None)],
            "the bogus bound is reported, naming the type that states it; got: {violations:?}"
        );
        assert!(
            reported[0].2.contains("type `Recent` declares"),
            "got: {}",
            reported[0].2
        );
    }

    /// A slot specializing another (slot-level `is_a`) is a subset claim:
    /// every value of the child is also a value of the parent. On the YAML
    /// path no reasoner runs, so a child value missing from the parent
    /// slot's values on the same record is a violation — not a silently
    /// widened parent set.
    #[test]
    fn a_child_slot_value_missing_from_its_parent_slot_is_a_violation() {
        const SPECIALIZING: &str = "\
name: s
classes:
  Benchmark:
    tree_root: true
    attributes:
      id:
        identifier: true
      answers:
        range: Answer
        multivalued: true
        inlined_as_list: true
  Answer:
    attributes:
      id:
        identifier: true
    slots: [expected_anchors, expected_citations]
slots:
  expected_anchors:
    range: string
    multivalued: true
  expected_citations:
    is_a: expected_anchors
    range: string
    multivalued: true
";
        let schema: crate::linkml::SchemaDefinition =
            serde_norway::from_str(SPECIALIZING).expect("parse schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nanswers:\n  - id: a1\n    expected_anchors: [rec-a, rec-b]\n    expected_citations: [rec-b, rec-x]\n",
        )
        .expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.iter().any(|v| {
                let s = v.to_string();
                s.contains("rec-x") && s.contains("expected_anchors")
            }),
            "the value outside the parent set must be reported, naming both; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
        assert!(
            !violations.iter().any(|v| matches!(&v.kind, ViolationKind::OutsideSpecializedSlot { value, .. } if value_display(value).contains("rec-b"))),
            "a value the parent also holds conforms; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );

        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nanswers:\n  - id: a1\n    expected_anchors: [rec-a, rec-b]\n    expected_citations: [rec-a]\n",
        )
        .expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.is_empty(),
            "a subset conforms; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    /// The subset check follows the kind check's number semantics: `5`
    /// and `5.0` denote one value, so YAML spelling differences between
    /// the parent's and child's numerals do not fabricate violations.
    #[test]
    fn an_integral_spelling_difference_is_not_a_containment_violation() {
        const SPECIALIZING: &str = "\
name: s
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      items:
        range: Item
        multivalued: true
        inlined_as_list: true
  Item:
    attributes:
      id:
        identifier: true
    slots: [readings, flagged]
slots:
  readings:
    range: float
    multivalued: true
  flagged:
    is_a: readings
    range: float
    multivalued: true
";
        let schema: crate::linkml::SchemaDefinition =
            serde_norway::from_str(SPECIALIZING).expect("parse schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: r1\nitems:\n  - id: i1\n    readings: [5.0, 2.5]\n    flagged: [5]\n",
        )
        .expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.is_empty(),
            "5 is among [5.0, 2.5]; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    /// Numeric containment is by value, both ways: a child numeral equal
    /// to no parent numeral is a violation, and a NaN is contained only
    /// when the parent also holds a NaN.
    #[test]
    fn numeric_containment_is_by_value_and_nan_only_matches_nan() {
        const SPECIALIZING: &str = "\
name: s
classes:
  Root:
    tree_root: true
    attributes:
      id:
        identifier: true
      items:
        range: Item
        multivalued: true
        inlined_as_list: true
  Item:
    attributes:
      id:
        identifier: true
    slots: [readings, flagged]
slots:
  readings:
    range: float
    multivalued: true
  flagged:
    is_a: readings
    range: float
    multivalued: true
";
        let schema: crate::linkml::SchemaDefinition =
            serde_norway::from_str(SPECIALIZING).expect("parse schema");
        let validate = |data: &str| {
            let data: serde_norway::Value = serde_norway::from_str(data).expect("parse data");
            let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
            validate_instances(&schema, &set)
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
        };

        let violations =
            validate("id: r1\nitems:\n  - id: i1\n    readings: [2.5]\n    flagged: [5]\n");
        assert!(
            violations.iter().any(|v| v.contains("flagged")),
            "5 is not among [2.5]; got: {violations:?}"
        );

        let violations =
            validate("id: r1\nitems:\n  - id: i1\n    readings: [1.0]\n    flagged: [.nan]\n");
        assert!(
            violations.iter().any(|v| v.contains("flagged")),
            "a NaN is not among [1.0]; got: {violations:?}"
        );

        let violations =
            validate("id: r1\nitems:\n  - id: i1\n    readings: [.nan]\n    flagged: [.nan]\n");
        assert!(
            violations.is_empty(),
            "a NaN parent contains a NaN child; got: {violations:?}"
        );
    }

    /// The subset check fires for class-ranged slots exactly as it does
    /// for scalar ones: a citation referencing a record the anchors don't
    /// is a violation, whether or not the target record resolves.
    #[test]
    fn a_class_ranged_child_value_outside_its_parent_is_a_violation() {
        const CLASSY: &str = "\
name: s
classes:
  Rec:
    slots: [id]
  Thing:
    tree_root: true
    slots: [id, anchors, citations]
slots:
  id:
    identifier: true
  anchors:
    range: Rec
    multivalued: true
  citations:
    is_a: anchors
    range: Rec
    multivalued: true
";
        let schema: crate::linkml::SchemaDefinition =
            serde_norway::from_str(CLASSY).expect("parse schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: t1\ncitations: [a]\n").expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.iter().any(|v| {
                let s = v.to_string();
                s.contains("citations") && s.contains("anchors")
            }),
            "a citation with no anchor must violate at a class range too; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );

        let data: serde_norway::Value =
            serde_norway::from_str("id: t1\nanchors: [a, b]\ncitations: [a]\n")
                .expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            !violations
                .iter()
                .any(|v| matches!(v.kind, ViolationKind::OutsideSpecializedSlot { .. })),
            "a citation among the anchors conforms; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    /// The subset check compares typed values, not display strings: a
    /// literal spelled like a reference's target is not that reference,
    /// so it does not count as contained.
    #[test]
    fn a_literal_spelled_like_a_reference_target_is_not_contained() {
        const SPECIALIZING: &str = "\
name: s
classes:
  Benchmark:
    tree_root: true
    attributes:
      id:
        identifier: true
      recs:
        range: Rec
        multivalued: true
        inlined_as_list: true
      answers:
        range: Answer
        multivalued: true
        inlined_as_list: true
  Rec:
    attributes:
      id:
        identifier: true
  Answer:
    attributes:
      id:
        identifier: true
    slots: [expected_anchors, expected_citations]
slots:
  expected_anchors:
    range: Rec
    multivalued: true
  expected_citations:
    is_a: expected_anchors
    range: string
    multivalued: true
";
        let schema: crate::linkml::SchemaDefinition =
            serde_norway::from_str(SPECIALIZING).expect("parse schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\nrecs:\n  - id: rec-a\nanswers:\n  - id: a1\n    expected_anchors: [rec-a]\n    expected_citations: [rec-a]\n",
        )
        .expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.iter().any(|v| {
                let s = v.to_string();
                s.contains("expected_citations") && s.contains("rec-a")
            }),
            "a string literal is not the reference it happens to spell; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    /// A custom `types:` entry types through its `typeof` chain, and a
    /// range that resolves to no known primitive is never guessed at.
    #[test]
    fn a_custom_type_enforces_its_base_and_an_unknown_range_is_skipped() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "name: s\ntypes:\n  Score:\n    typeof: integer\nclasses:\n  Item:\n    tree_root: true\n    attributes:\n      id:\n        identifier: true\n      score:\n        range: Score\n      free:\n        range: Mystery\n",
        )
        .expect("parse schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: x1\nscore: not a number\nfree: 12\n").expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.iter().any(|v| matches!(&v.kind, ViolationKind::ScalarKindOutsideRange { slot, .. } if slot == "score")),
            "the typeof chain resolves Score to integer; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
        assert!(
            !violations.iter().any(|v| matches!(&v.kind, ViolationKind::ScalarKindOutsideRange { slot, .. } if slot == "free")),
            "an unresolvable range is the dangling diagnostic's problem, \
             not a typing guess; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    /// The schema's `default_range` types every slot that states no range
    /// of its own (materialized at load), so data violating the default is
    /// a violation — not a silent pass.
    #[test]
    fn a_value_violating_the_default_range_is_a_violation() {
        let mut schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "name: s\ndefault_range: string\nclasses:\n  Item:\n    tree_root: true\n    attributes:\n      id:\n        identifier: true\n        range: string\n      question:\n        required: true\n",
        )
        .expect("parse schema");
        crate::linkml_resolve::materialize_default_range(&mut schema);
        let data: serde_norway::Value =
            serde_norway::from_str("id: x1\nquestion: 42\n").expect("parse data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        assert!(
            violations
                .iter()
                .any(|v| matches!(&v.kind, ViolationKind::ScalarKindOutsideRange { slot, .. } if slot == "question")),
            "an integer at a string-defaulted slot must be reported; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn conforming_data_has_no_violations() {
        let d = data(
            "\
wines:
  - id: chateauMorgon
    name: Château Morgon
    produced_by: morgonEstate
wineries:
  - id: morgonEstate
    name: Morgon Estate
",
        );
        assert!(validate_instance_data(&schema(), &d).is_empty());
    }

    #[test]
    fn duplicate_identifier_across_records_is_a_violation() {
        // Three wines claim the same id; the reader dedupes them for display, so
        // the validator reads the collision from `duplicate_ids`. The clashing
        // id is reported once, however many records claim it.
        let d = data(
            "wines:\n  - id: w1\n    name: A\n  - id: w1\n    name: B\n  - id: w1\n    name: C\n",
        );
        let v = validate_instance_data(&schema(), &d);
        assert_eq!(v.len(), 1, "one duplicated identifier, reported once");
        assert_eq!(v[0].record, "w1");
        assert!(
            matches!(&v[0].kind, ViolationKind::DuplicateIdentifier { id } if id == "w1"),
            "got: {}",
            v[0].detail()
        );
    }

    #[test]
    fn a_field_the_class_does_not_declare_is_a_violation() {
        // An undeclared field is not dropped: it renders in the docs and is
        // emitted as an RDF property minted in the schema's own namespace. So a
        // typo invents an ontology property, and the slot actually meant stays
        // absent. Report it rather than letting the writers assert it.
        let d = data("wines:\n  - id: w1\n    name: Morgon\n    colour: red\n");
        let v = validate_instance_data(&schema(), &d);
        assert_eq!(
            v.len(),
            1,
            "one undeclared field, reported once; got: {v:?}"
        );
        assert_eq!(v[0].record, "w1");
        assert!(
            matches!(&v[0].kind, ViolationKind::UndeclaredField(f) if f.field == "colour" && f.class == "Wine"),
            "the violation must name the field and the class; got: {}",
            v[0].detail()
        );
    }

    #[test]
    fn an_inlined_object_sharing_a_top_level_records_id_is_not_a_duplicate() {
        // The same winery is inlined in a wine and listed as a top-level record;
        // that's one entity referenced two ways, not two records — no violation.
        // The slot declares inlining, so the inline spelling itself is legal.
        let mut schema = schema();
        schema
            .classes
            .get_mut("Wine")
            .unwrap()
            .attributes
            .get_mut("produced_by")
            .unwrap()
            .inlined = Some(true);
        let d = data(
            "\
wines:
  - id: w1
    name: A
    produced_by:
      id: morgonEstate
      name: Morgon Estate
wineries:
  - id: morgonEstate
    name: Morgon Estate
",
        );
        assert!(validate_instance_data(&schema, &d).is_empty());
    }

    /// The violations of `yaml` against the depot schema, whose `Stamp`
    /// declares no identifier or key, with its `value` made required.
    fn depot_violations(yaml: &str) -> Vec<Violation> {
        let mut schema: SchemaDefinition =
            serde_norway::from_str(include_str!("../tests/fixtures/depot.yaml"))
                .expect("parse schema");
        crate::linkml_resolve::materialize_default_range(&mut schema);
        let stamp = schema.classes.get_mut("Stamp").expect("Stamp");
        stamp.attributes.get_mut("value").expect("value").required = Some(true);
        validate_instance_data(&schema, &data(&format!("id: d0\n{yaml}")))
    }

    #[test]
    fn records_with_no_identifier_sharing_a_name_are_not_duplicates() {
        let v = depot_violations(
            "\
parcels:
  - id: p1
    stamps:
      - {name: north, value: 1}
      - {name: north, value: 2}
",
        );
        assert_eq!(v, vec![], "a name is not an identifier to duplicate");
    }

    #[test]
    fn a_violation_on_a_record_with_no_identifier_names_its_place() {
        let v = depot_violations(
            "\
parcels:
  - id: p1
    stamps:
      - {name: north, value: 1}
      - {name: north}
",
        );
        assert_eq!(
            v,
            vec![Violation {
                record: "p1.stamps[1]".to_string(),
                kind: ViolationKind::RequiredSlotAbsent {
                    class: "Stamp".to_string(),
                    slot: "value".to_string(),
                },
            }]
        );
    }

    #[test]
    fn a_name_does_not_stand_in_for_a_record_with_no_identifier() {
        let v = depot_violations(
            "\
parcels:
  - id: p1
    stamps: [{name: north, value: 1}]
  - id: p2
    stamps: [north]
",
        );
        assert!(
            matches!(v.as_slice(), [one] if one.record == "p2"
                && matches!(&one.kind, ViolationKind::DanglingReference(d) if d.target == "north")),
            "`north` names no record, as in LinkML, where a string cannot stand \
             where such a record belongs; got: {v:?}"
        );
    }

    /// The records `conformance/probe_slot_usage_overrides.py` hands
    /// `linkml-validate`, with its verdicts: a nearer `slot_usage` stating
    /// `required: false` or `multivalued: false` wins over a farther `true`.
    #[test]
    fn a_slot_usage_stating_false_decides_what_verify_requires_and_repeats() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "\
name: o
default_range: string
slots:
  id: {identifier: true}
  name: {required: true}
  label: {}
  tags: {multivalued: true}
  codes: {}
classes:
  Box:
    tree_root: true
    attributes:
      drafts: {range: Draft, multivalued: true, inlined_as_list: true}
      singles: {range: Single, multivalued: true, inlined_as_list: true}
      bases: {range: Base, multivalued: true, inlined_as_list: true}
      children: {range: Child, multivalued: true, inlined_as_list: true}
  Draft:
    slots: [id, name]
    slot_usage:
      name: {required: false}
  Single:
    slots: [id, tags]
    slot_usage:
      tags: {multivalued: false}
  Base:
    slots: [id, label, codes]
    slot_usage:
      label: {required: true}
      codes: {multivalued: true}
  Child:
    is_a: Base
    slot_usage:
      label: {required: false}
      codes: {multivalued: false}
",
        )
        .expect("schema");
        let d = data(
            "\
drafts:
  - id: draft-without-name
singles:
  - id: single-with-two-tags
    tags: [a, b]
bases:
  - id: base-without-label
  - id: base-with-two-codes
    label: L
    codes: [a, b]
children:
  - id: child-without-label
  - id: child-with-two-codes
    codes: [a, b]
",
        );
        let violations = validate_instance_data(&schema, &d);
        let mut flagged = records_and_kinds(&violations);
        flagged.sort_unstable();
        assert_eq!(
            flagged,
            [
                ("base-without-label", kind::REQUIRED_SLOT_ABSENT),
                ("child-with-two-codes", kind::VALUE_SHAPE_OUTSIDE_RANGE),
                ("single-with-two-tags", kind::VALUE_SHAPE_OUTSIDE_RANGE),
            ],
            "linkml-validate rejects exactly these three records"
        );
    }

    #[test]
    fn missing_required_slot_is_a_violation_naming_record_and_slot() {
        // The wine omits its required `name`.
        let d = data(
            "\
wines:
  - id: chateauMorgon
    produced_by: morgonEstate
wineries:
  - id: morgonEstate
    name: Morgon Estate
",
        );
        let violations = validate_instance_data(&schema(), &d);
        assert_eq!(violations.len(), 1, "one missing required slot");
        assert_eq!(violations[0].record, "chateauMorgon");
        assert!(
            matches!(&violations[0].kind, ViolationKind::RequiredSlotAbsent { class, slot } if slot == "name" && class == "Wine"),
            "detail names the missing slot and class; got: {}",
            violations[0].detail()
        );
    }

    #[test]
    fn dangling_reference_is_a_violation() {
        let d = data(
            "\
wines:
  - id: chateauMorgon
    name: Château Morgon
    produced_by: ghostWinery
wineries:
  - id: morgonEstate
    name: Morgon Estate
",
        );
        let violations = validate_instance_data(&schema(), &d);
        assert_eq!(violations.len(), 1, "one dangling reference");
        assert_eq!(violations[0].record, "chateauMorgon");
        assert!(
            matches!(&violations[0].kind, ViolationKind::DanglingReference(d) if d.target == "ghostWinery"),
            "got: {:?}",
            violations[0].kind
        );
    }

    #[test]
    fn identifier_supplied_as_map_key_satisfies_the_identifier_slot() {
        // An identifier or key is required without the flag. In an
        // identifier-keyed mapping the key supplies it; a listed record must
        // give it as a field.
        let keyed = data("wineries:\n  morgonEstate:\n    name: Morgon Estate\n");
        let listed = data("wineries:\n  - name: Morgon Estate\n");
        for marks in ["identifier", "key"] {
            let mut schema = schema();
            let id = schema
                .classes
                .get_mut("Winery")
                .unwrap()
                .attributes
                .get_mut("id")
                .unwrap();
            id.identifier = marks == "identifier";
            id.key = marks == "key";

            assert!(
                validate_instance_data(&schema, &keyed).is_empty(),
                "the map key supplies the {marks}; name is present"
            );
            let violations = validate_instance_data(&schema, &listed);
            assert!(
                matches!(violations.as_slice(), [v] if matches!(&v.kind,
                    ViolationKind::RequiredSlotAbsent { class, slot } if class == "Winery" && slot == "id")),
                "a listed record without its {marks} is missing a required slot; got: {violations:?}"
            );
        }
    }

    #[test]
    fn optional_slot_absent_is_not_a_violation() {
        // `produced_by` is optional; a wine without it still conforms — an
        // absent optional slot must not be flagged like a required one.
        let d = data("wines:\n  - id: soloWine\n    name: Solo\n");
        assert!(validate_instance_data(&schema(), &d).is_empty());
    }

    #[test]
    fn missing_required_slot_in_identifier_keyed_collection_is_flagged() {
        // wineries as an identifier-keyed mapping: `badWinery` supplies its id
        // via the key but omits the required `name`, which must still be caught.
        let d = data("wineries:\n  badWinery: {}\n");
        let violations = validate_instance_data(&schema(), &d);
        assert_eq!(violations.len(), 1, "the required name is missing");
        assert_eq!(violations[0].record, "badWinery");
        assert!(
            matches!(&violations[0].kind, ViolationKind::RequiredSlotAbsent { slot, .. } if slot == "name"),
            "the missing slot is named; got: {}",
            violations[0].detail()
        );
    }

    #[test]
    fn non_mapping_data_is_one_structural_violation() {
        let d = data("- just\n- a\n- list\n");
        let violations = validate_instance_data(&schema(), &d);
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].kind, ViolationKind::DataNotAMapping);
    }

    /// A schema exercising each cardinality bound: a single-valued slot and a
    /// multivalued slot bounded `2..3`.
    const CARD_SCHEMA: &str = "\
name: C
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      items:
        range: Item
        multivalued: true
        inlined_as_list: true
  Item:
    attributes:
      id:
        identifier: true
      color:
        range: string
      tags:
        range: string
        multivalued: true
        minimum_cardinality: 2
        maximum_cardinality: 3
";

    fn card_schema() -> SchemaDefinition {
        serde_norway::from_str(CARD_SCHEMA).expect("parse card schema")
    }

    #[test]
    fn cardinality_bounds_conform() {
        // `tags` at exactly its maximum of 3 conforms — pins the `>` boundary
        // (a count equal to the max must not be flagged as exceeding it).
        let d = data("items:\n  - id: a\n    color: red\n    tags: [x, y, z]\n");
        assert!(
            validate_instances(
                &card_schema(),
                &InstanceSet::from_linkml_data(&card_schema(), &d)
            )
            .is_empty()
        );
    }

    #[test]
    fn single_valued_slot_given_a_list_is_a_violation() {
        let d = data("items:\n  - id: a\n    color: [red, blue]\n    tags: [x, y]\n");
        let v = validate_instance_data(&card_schema(), &d);
        assert_eq!(v.len(), 1, "color is single-valued; got: {v:?}");
        assert!(
            matches!(&v[0].kind, ViolationKind::ValueShapeOutsideRange { slot, shape, .. } if slot == "color" && shape == "a list"),
            "got: {}",
            v[0].detail()
        );
    }

    #[test]
    fn multivalued_below_minimum_is_a_violation() {
        let d = data("items:\n  - id: a\n    tags: [x]\n");
        let v = validate_instance_data(&card_schema(), &d);
        assert_eq!(v.len(), 1, "tags has one value, minimum is two");
        assert!(
            matches!(&v[0].kind, ViolationKind::FewerValuesThanMinimum { slot, count, minimum, .. } if slot == "tags" && *count == 1 && *minimum == 2),
            "got: {}",
            v[0].detail()
        );
        assert_eq!(
            validate_instance_data(&card_schema(), &data("items:\n  - id: a\n    tags: x\n"))
                .iter()
                .map(Finding::kind)
                .collect::<Vec<_>>(),
            vec![kind::VALUE_NOT_A_LIST],
            "one value where a list belongs is that finding alone, not also below the minimum"
        );
    }

    #[test]
    fn multivalued_above_maximum_is_a_violation() {
        let d = data("items:\n  - id: a\n    tags: [w, x, y, z]\n");
        let v = validate_instance_data(&card_schema(), &d);
        assert_eq!(v.len(), 1, "tags has four values, maximum is three");
        assert!(
            matches!(&v[0].kind, ViolationKind::MoreValuesThanMaximum { slot, count, maximum, .. } if slot == "tags" && *count == 4 && *maximum == 3),
            "got: {}",
            v[0].detail()
        );
    }

    /// An enum-ranged slot and a `0.0..1.0`-bounded numeric slot.
    const VALUE_SCHEMA: &str = "\
name: V
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
      items:
        range: Item
        multivalued: true
        inlined_as_list: true
  Item:
    attributes:
      id:
        identifier: true
      color:
        range: ColorEnum
      strength:
        range: float
        minimum_value: 0.0
        maximum_value: 1.0
      level:
        range: float
        minimum_value: 1.0
      code:
        range: string
        pattern: \"^[A-Z]{3}$\"
enums:
  ColorEnum:
    permissible_values:
      red:
      white:
";

    fn value_schema() -> SchemaDefinition {
        serde_norway::from_str(VALUE_SCHEMA).expect("parse value schema")
    }

    fn value_violations(yaml: &str) -> Vec<Violation> {
        validate_instance_data(&value_schema(), &data(yaml))
    }

    #[test]
    fn a_record_typed_as_an_abstract_or_mixin_class_is_checked_like_any_other() {
        // linkml-validate enforces neither flag, so neither is a violation
        // here; the class's own constraints still apply.
        for flag in ["abstract", "mixin"] {
            let schema: SchemaDefinition = serde_norway::from_str(&format!(
                "name: s
classes:
  Shelf:
    tree_root: true
    attributes:
      items: {{range: Grouping, multivalued: true, inlined_as_list: true}}
  Grouping:
    {flag}: true
    attributes:
      label: {{required: true}}
"
            ))
            .expect("parse schema");
            let conforming = validate_instance_data(&schema, &data("items:\n  - label: a\n"));
            assert!(
                conforming.is_empty(),
                "{flag}; got: {:?}",
                conforming.iter().map(Violation::detail).collect::<Vec<_>>()
            );
            let missing = validate_instance_data(&schema, &data("items:\n  - {}\n"));
            assert_eq!(
                missing.len(),
                1,
                "{flag}: the required slot is still checked"
            );
        }
    }

    #[test]
    fn numeric_values_exactly_on_the_bounds_conform() {
        // strength at exactly its minimum (0.0) and exactly its maximum (1.0)
        // both conform — pins the `<`/`>` boundaries.
        assert!(value_violations("items:\n  - id: lo\n    strength: 0.0\n").is_empty());
        assert!(value_violations("items:\n  - id: hi\n    strength: 1.0\n").is_empty());
    }

    #[test]
    fn single_bounded_slot_below_its_only_minimum_is_a_violation() {
        // `level` declares only a minimum — pins that either bound alone
        // engages the numeric checks.
        let v = value_violations("items:\n  - id: a\n    level: 0.5\n");
        assert_eq!(v.len(), 1);
        assert!(
            matches!(&v[0].kind, ViolationKind::BelowMinimum { slot, .. } if slot == "level"),
            "got: {}",
            v[0].detail()
        );
    }

    #[test]
    fn value_matching_the_pattern_conforms() {
        // `code` must match `^[A-Z]{3}$`.
        assert!(value_violations("items:\n  - id: a\n    code: ABC\n").is_empty());
    }

    #[test]
    fn value_not_matching_the_pattern_is_a_violation() {
        let v = value_violations("items:\n  - id: a\n    code: abcd\n");
        assert_eq!(v.len(), 1);
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::PatternMismatch { slot, value, pattern, .. }
                    if slot == "code" && value == "abcd" && pattern == "^[A-Z]{3}$"
            ),
            "got: {}",
            v[0].detail()
        );
    }

    #[test]
    fn object_where_a_scalar_range_is_declared_is_a_range_kind_violation() {
        // `code` has range `string`; an object there is the wrong kind.
        let v = value_violations("items:\n  - id: a\n    code:\n      nested: x\n");
        assert_eq!(v.len(), 1);
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::ValueShapeOutsideRange { slot, shape, ranges, .. }
                    if slot == "code" && shape == "an object" && ranges == &["string"]
            ),
            "got: {}",
            v[0].detail()
        );
    }

    #[test]
    fn non_reference_scalar_where_a_class_range_is_declared_is_a_range_kind_violation() {
        // `produced_by` has range `Winery` (a class); a bare number can't be a
        // reference to one.
        let d = data("wines:\n  - id: w1\n    name: W\n    produced_by: 42\n");
        let v = validate_instance_data(&schema(), &d);
        assert_eq!(v.len(), 1);
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::ValueShapeOutsideRange { slot, shape, ranges, .. }
                    if slot == "produced_by" && shape == "a number" && ranges == &["Winery"]
            ),
            "got: {}",
            v[0].detail()
        );

        // A boolean at the same class-ranged slot names its kind distinctly.
        let d = data("wines:\n  - id: w2\n    name: W\n    produced_by: true\n");
        let v = validate_instance_data(&schema(), &d);
        assert_eq!(v.len(), 1);
        assert!(
            matches!(&v[0].kind, ViolationKind::ValueShapeOutsideRange { shape, .. } if shape == "a boolean"),
            "got: {:?}",
            v[0].kind
        );
    }

    /// A class-ranged slot whose range has an identifier and that declares
    /// neither `inlined` nor `inlined_as_list` holds references, so a record
    /// authored inline there is a violation naming the slot. A slot that
    /// declares inlining, and a slot ranged on a class with no identifier
    /// (always inlined), accept inline records.
    #[test]
    fn an_inline_record_where_references_are_declared_is_a_violation() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "\
name: Library
default_range: string
classes:
  Library:
    tree_root: true
    attributes:
      books: {range: Book, multivalued: true}
      shelved: {range: Book, multivalued: true, inlined_as_list: true}
  Book:
    attributes:
      id: {identifier: true}
      title: {}
      sequel: {range: Book}
      notes: {range: Note, multivalued: true, inlined_as_list: true}
  Note:
    attributes:
      text: {}
",
        )
        .expect("parse schema");
        let d = data(
            "\
books:
  - {id: b1, title: One, sequel: {id: b2, title: Two}}
  - b3
shelved:
  - {id: b3, title: Three, notes: [{text: fine}]}
",
        );

        let mut v = validate_instance_data(&schema, &d);
        v.sort_by(|a, b| a.record.cmp(&b.record));

        assert_eq!(
            v.len(),
            2,
            "one finding per undeclared inline site; got: {:?}",
            v.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
        assert!(
            v[0].record == "(root)"
                && matches!(
                    &v[0].kind,
                    ViolationKind::UndeclaredInlining(u)
                        if u.slot == "books" && u.ranges == ["Book"] && u.count == 1
                ),
            "the container's `books` collection inlines b1 (b3 is a reference); got: {}",
            v[0]
        );
        assert!(
            v[1].record == "b1"
                && matches!(
                    &v[1].kind,
                    ViolationKind::UndeclaredInlining(u) if u.slot == "sequel" && u.count == 1
                ),
            "b1's `sequel` inlines b2; got: {}",
            v[1]
        );
        assert!(
            v[0].detail().contains("`inlined_as_list: true`"),
            "the message names the declaration that makes the shape legal; got: {}",
            v[0].detail()
        );
        assert!(
            v[1].detail().contains("declare `inlined: true`, or")
                && !v[1].detail().contains("`inlined_as_list: true`"),
            "a single-valued slot is offered only `inlined: true`; got: {}",
            v[1].detail()
        );
    }

    /// A slot that wrote `inlined: false` is told so, rather than told it
    /// declared nothing.
    #[test]
    fn the_inlining_message_quotes_an_explicit_inlined_false() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "\
name: Shed
default_range: string
classes:
  Shed:
    tree_root: true
    attributes:
      things: {range: Thing, multivalued: true, inlined: false}
  Thing:
    attributes:
      id: {identifier: true}
",
        )
        .expect("parse schema");

        let v = validate_instance_data(&schema, &data("things:\n  - {id: t1}\n"));

        assert_eq!(v.len(), 1, "got: {v:?}");
        assert!(
            v[0].detail().contains("(`inlined: false`)"),
            "got: {}",
            v[0].detail()
        );
    }

    /// A container that carries an identifier is named by it, as every
    /// other finding on it is, not by the `(root)` placeholder.
    #[test]
    fn an_identified_containers_inlining_finding_names_it_by_its_id() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "\
name: Shed
default_range: string
classes:
  Shed:
    tree_root: true
    attributes:
      id: {identifier: true}
      things: {range: Thing, multivalued: true}
  Thing:
    attributes:
      id: {identifier: true}
",
        )
        .expect("parse schema");

        let v = validate_instance_data(&schema, &data("id: shed1\nthings:\n  - {id: t1}\n"));

        assert_eq!(v.len(), 1, "got: {v:?}");
        assert_eq!(v[0].record, "shed1", "got: {}", v[0]);
    }

    /// Inlining declared through `slot_usage` on a shared slot counts
    /// exactly as it would declared on an attribute.
    #[test]
    fn inlining_declared_through_slot_usage_is_honored() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "\
name: Shed
default_range: string
slots:
  things: {range: Thing, multivalued: true}
classes:
  Shed:
    tree_root: true
    slots: [things]
    slot_usage:
      things: {inlined_as_list: true}
  Thing:
    attributes:
      id: {identifier: true}
",
        )
        .expect("parse schema");

        let v = validate_instance_data(&schema, &data("things:\n  - {id: t1}\n"));

        assert!(v.is_empty(), "got: {v:?}");
    }

    #[test]
    fn invalid_pattern_in_the_schema_is_reported_not_panicked() {
        // `[` and `(` are unterminated: the validator reports each rather
        // than crashing when compiling the regex, whether the slot states it
        // or the type its range or a union branch names.
        let schema: SchemaDefinition = serde_norway::from_str(
            r#"
name: P
default_range: string
types:
  Broken: {typeof: string, pattern: "("}
classes:
  Root:
    tree_root: true
    attributes:
      items: {range: Item, multivalued: true, inlined_as_list: true}
  Item:
    attributes:
      id: {identifier: true}
      code: {range: string, pattern: "["}
      typed: {range: Broken}
      branched: {any_of: [{range: Broken}, {range: integer}]}
"#,
        )
        .expect("parse schema");
        let v = validate_instance_data(
            &schema,
            &data("items:\n  - {id: a, code: x, typed: x, branched: x}\n"),
        );
        let reported: Vec<_> = v
            .iter()
            .filter_map(|v| match &v.kind {
                ViolationKind::InvalidPattern {
                    slot,
                    pattern,
                    of_type,
                    ..
                } => Some((slot.as_str(), pattern.as_str(), of_type.as_deref())),
                _ => None,
            })
            .collect();
        let said: Vec<_> = v.iter().map(ToString::to_string).collect();
        assert_eq!(
            reported,
            [
                ("branched", "(", Some("Broken")),
                ("code", "[", None),
                ("typed", "(", Some("Broken"))
            ],
            "got: {said:?}"
        );
        assert!(
            said[2].ends_with(
                "slot `typed` (class `Item`) has an invalid pattern `(` of type `Broken`"
            ),
            "a pattern a type states names the type; got: {}",
            said[2]
        );
        assert!(
            said[1].ends_with("has an invalid pattern `[`"),
            "the slot's own pattern names no type; got: {}",
            said[1]
        );
    }

    #[test]
    fn enum_and_bounds_conform() {
        assert!(
            value_violations("items:\n  - id: a\n    color: red\n    strength: 0.5\n").is_empty()
        );
    }

    #[test]
    fn value_outside_enum_is_a_violation() {
        let v = value_violations("items:\n  - id: a\n    color: blue\n");
        assert_eq!(v.len(), 1);
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::NotAPermissibleValue { enum_name, value, .. }
                    if enum_name == "ColorEnum" && matches!(value, ScalarValue::String(s) if s == "blue")
            ),
            "got: {}",
            v[0].detail()
        );
    }

    /// As LinkML's validator has it: the schema `gen-json-schema` writes for
    /// such an enum is a string (`conformance/probe_enum_definitions.py`).
    #[test]
    fn an_enum_that_lists_no_values_takes_any_string_and_nothing_else() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "\
name: s
enums:
  Open: {}
classes:
  Parcel:
    tree_root: true
    attributes:
      held: {range: Open}
      either: {any_of: [{range: Open}, {range: integer}]}
",
        )
        .expect("parse schema");
        let conforms = |yaml: &str| {
            let set = InstanceSet::from_linkml_data(&schema, &data(yaml));
            validate_instances(&schema, &set).is_empty()
        };

        for (record, expected) in [
            ("held: anything", true),
            ("held: 3", false),
            ("either: anything", true),
            ("either: true", false),
        ] {
            assert_eq!(conforms(record), expected, "`{record}`");
        }
    }

    #[test]
    fn numeric_below_minimum_is_a_violation() {
        let v = value_violations("items:\n  - id: a\n    strength: -0.5\n");
        assert_eq!(v.len(), 1);
        assert!(
            matches!(v[0].kind, ViolationKind::BelowMinimum { .. }),
            "got: {}",
            v[0].detail()
        );
    }

    #[test]
    fn numeric_above_maximum_is_a_violation() {
        let v = value_violations("items:\n  - id: a\n    strength: 1.5\n");
        assert_eq!(v.len(), 1);
        assert!(
            matches!(v[0].kind, ViolationKind::AboveMaximum { .. }),
            "got: {}",
            v[0].detail()
        );
    }

    #[test]
    fn a_wrong_kinded_value_at_a_bounded_slot_yields_one_report() {
        // The kind check fires and suppresses the bounds check — a string at
        // a bounded float slot is one problem, reported once, not a panic
        // and not a double report.
        let v = value_violations("items:\n  - id: a\n    strength: high\n");
        assert_eq!(v.len(), 1, "one problem, one report; got: {v:?}");
        assert!(
            matches!(&v[0].kind, ViolationKind::ScalarKindOutsideRange { primitives, .. } if primitives == &["float"]),
            "the kind mismatch names the declared range; got: {}",
            v[0].detail()
        );
    }

    /// Conditional-requirement rules, in the shape a consumer schema actually
    /// writes them: a precondition matching one slot's value makes other slots
    /// required. Mirrors a deployment catalogue where an `actual` deployment
    /// must name its environment and provider, while a `planned` one need not.
    const RULE_SCHEMA: &str = "
id: https://example.org/rules
name: rules
default_range: string
enums:
  DeploymentStatus:
    permissible_values:
      planned:
      actual:
      possible:
classes:
  Catalog:
    tree_root: true
    attributes:
      deployments:
        range: Deployment
        multivalued: true
        inlined_as_list: true
      reviews:
        range: Review
        multivalued: true
        inlined_as_list: true
      shipments: {range: Shipment, multivalued: true, inlined_as_list: true}
      batches: {range: Batch, multivalued: true, inlined_as_list: true}
      tickets: {range: Ticket, multivalued: true, inlined_as_list: true}
      questions: {range: Question, multivalued: true, inlined_as_list: true}
  Deployment:
    attributes:
      id:
        identifier: true
      status:
        range: DeploymentStatus
      in_environment:
        range: string
      on_provider:
        range: string
    rules:
      - title: actual deployments are bound
        preconditions:
          slot_conditions:
            status:
              equals_string: actual
        postconditions:
          slot_conditions:
            in_environment:
              required: true
            on_provider:
              required: true
  Review:
    attributes:
      id:
        identifier: true
      verdict:
        range: string
      approved_by:
        range: string
      score:
        range: integer
    rules:
      - preconditions:
          slot_conditions:
            verdict:
              any_of:
                - equals_string: approved
                - equals_string: rejected
        postconditions:
          slot_conditions:
            approved_by:
              value_presence: PRESENT
            score:
              minimum_value: 1
              maximum_value: 5
  Shipment:
    attributes:
      id: {identifier: true}
      status: {range: string}
      cancelled_on: {range: string}
      weight: {range: integer}
    rules:
      - title: an open shipment is not cancelled
        preconditions:
          slot_conditions: {status: {equals_string: open}}
        postconditions:
          slot_conditions:
            cancelled_on: {value_presence: ABSENT}
      - title: express shipments weigh exactly five
        preconditions:
          slot_conditions: {status: {equals_string: express}}
        postconditions:
          slot_conditions:
            weight: {equals_number: 5}
  Batch:
    attributes:
      id: {identifier: true}
      kind: {range: string}
      items: {range: string, multivalued: true}
      code: {range: string}
      score: {range: integer}
    rules:
      - title: a bulk batch carries two or three items
        preconditions:
          slot_conditions: {kind: {equals_string: bulk}}
        postconditions:
          slot_conditions:
            items: {minimum_cardinality: 2, maximum_cardinality: 3}
      - title: a coded batch matches the code pattern
        preconditions:
          slot_conditions: {kind: {equals_string: coded}}
        postconditions:
          slot_conditions:
            code: {pattern: \"^B-[0-9]+$\"}
      - title: a scored batch meets the floor
        preconditions:
          slot_conditions: {kind: {equals_string: scored}}
        postconditions:
          slot_conditions:
            score: {minimum_value: 10}
  Question:
    attributes:
      id: {identifier: true}
      answer_kind: {range: string, multivalued: true}
      unconnected_anchors: {range: string, multivalued: true}
      sources: {range: string, multivalued: true}
    rules:
      - title: a closed-world negative states its absence
        preconditions:
          slot_conditions: {answer_kind: {equals_string: closed-world-negative}}
        postconditions:
          slot_conditions:
            unconnected_anchors: {value_presence: PRESENT}
      - title: an attributed question cites the vetted source
        preconditions:
          slot_conditions: {answer_kind: {equals_string: attribution}}
        postconditions:
          slot_conditions:
            sources: {equals_string: cited}
  Ticket:
    attributes:
      id: {identifier: true}
      tier: {range: string}
      owner: {range: string}
      escalated_to: {range: string}
    rules:
      - title: an escalated tier names someone
        preconditions:
          any_of:
            - slot_conditions: {tier: {equals_string: gold}}
            - slot_conditions: {tier: {equals_string: platinum}}
        postconditions:
          any_of:
            - slot_conditions: {owner: {value_presence: PRESENT}}
            - slot_conditions: {escalated_to: {value_presence: PRESENT}}
";

    fn rule_schema() -> SchemaDefinition {
        serde_norway::from_str(RULE_SCHEMA).expect("parse rule schema")
    }

    fn rule_violations(yaml: &str) -> Vec<Violation> {
        validate_instance_data(&rule_schema(), &data(yaml))
    }

    #[test]
    fn a_record_failing_a_rules_postcondition_is_a_violation() {
        let v = rule_violations("deployments:\n  - id: d1\n    status: actual\n");
        assert_eq!(
            v.len(),
            2,
            "an actual deployment missing both bindings violates the rule twice; got: {v:?}"
        );
        assert!(
            v.iter().any(|x| matches!(&x.kind, ViolationKind::RulePostconditionFailed { slot, .. } if slot == "in_environment"))
                && v.iter().any(|x| matches!(&x.kind, ViolationKind::RulePostconditionFailed { slot, .. } if slot == "on_provider")),
            "both governed slots should be named; got: {v:?}"
        );
        assert!(
            v.iter().all(|x| x.record == "d1"),
            "violations belong to the offending record; got: {v:?}"
        );
    }

    #[test]
    fn a_record_satisfying_a_rules_postcondition_conforms() {
        let v = rule_violations(
            "deployments:\n  - id: d1\n    status: actual\n    in_environment: prod\n    on_provider: aws\n",
        );
        assert!(v.is_empty(), "the rule is satisfied; got: {v:?}");
    }

    /// A slot whose range is an `any_of` class union, in the shape a
    /// provenance layer writes it: `qualifies` accepts a Claim or a Method,
    /// and `Hypothesis is_a Claim`.
    const UNION_SCHEMA: &str = "
id: https://example.org/union
name: union
default_range: string
slots:
  qualifies:
    any_of:
      - range: Claim
      - range: Method
classes:
  Root:
    tree_root: true
    attributes:
      states: {range: State, multivalued: true, inlined_as_list: true}
      claims: {range: Claim, multivalued: true, inlined_as_list: true}
      hypotheses: {range: Hypothesis, multivalued: true, inlined_as_list: true}
      methods: {range: Method, multivalued: true, inlined_as_list: true}
      questions: {range: Question, multivalued: true, inlined_as_list: true}
      notes: {range: Note, multivalued: true, inlined_as_list: true}
      tags: {range: Tag, multivalued: true, inlined_as_list: true}
      tickets: {range: Ticket, multivalued: true, inlined_as_list: true}
      squares: {range: Square, multivalued: true, inlined_as_list: true}
      loops: {range: Loop, multivalued: true, inlined_as_list: true}
      persons: {range: Person, multivalued: true, inlined_as_list: true}
  State:
    attributes:
      id: {identifier: true}
    slots: [qualifies]
  Claim:
    attributes:
      id: {identifier: true}
  Hypothesis:
    is_a: Claim
  Method:
    attributes:
      id: {identifier: true}
  Question:
    attributes:
      id: {identifier: true}
  Note:
    attributes:
      id: {identifier: true}
      about: {range: Claim}
      boxed: {range: Claim, any_of: [{range: integer}, {range: string}]}
      numbered: {range: Claim, any_of: [{range: integer}]}
      lettered: {range: Claim, any_of: [{range: string, pattern: '^x'}]}
      ticket: {range: Ticket}
      counted: {range: Ticket, any_of: [{range: integer}]}
      parceled: {range: Claim, any_of: [{range: Note}]}
      filed: {range: Claim, any_of: [{range: Note}, {range: integer}]}
      drawn: {any_of: [{range: Shape}]}
      authored: {range: Named}
      signed: {any_of: [{range: Named}, {range: Method}]}
  Named: {mixin: true}
  Person:
    mixins: [Named]
    attributes:
      id: {identifier: true}
  Shape: {}
  Square:
    is_a: Shape
    attributes:
      id: {identifier: true}
  Ticket:
    attributes:
      id: {identifier: true, range: integer}
  Tag:
    attributes:
      id: {identifier: true}
    slots: [qualifies]
    slot_usage:
      qualifies: {range: string}
  Loop:
    is_a: Knot
    attributes:
      id: {identifier: true}
  Knot:
    is_a: Loop
";

    fn union_schema() -> SchemaDefinition {
        let mut schema: SchemaDefinition =
            serde_norway::from_str(UNION_SCHEMA).expect("parse union schema");
        let named: Vec<(String, crate::linkml::ClassDefinition)> = schema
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

    fn union_violations(yaml: &str) -> Vec<Violation> {
        validate_instance_data(&union_schema(), &data(yaml))
    }

    #[test]
    fn data_matching_no_tree_root_is_a_violation_naming_the_candidates() {
        // The old behaviour read such a file against whichever root sorted
        // first and reported nothing, so an empty result looked like a pass.
        let mut schema = SchemaDefinition::new("estate");
        schema.default_range = Some("string".to_string());
        for name in ["Enterprise", "ProviderCatalog"] {
            let mut root = ClassDefinition::new(name);
            root.tree_root = true;
            let mut slot = SlotDefinition::new(if name == "Enterprise" {
                "deployments"
            } else {
                "providers"
            });
            slot.range = Some("Thing".to_string());
            slot.multivalued = Some(true);
            root.attributes.insert(slot.name.clone(), slot);
            schema.classes.insert(name.to_string(), root);
        }
        let mut thing = ClassDefinition::new("Thing");
        let mut id = SlotDefinition::new("id");
        id.identifier = true;
        thing.attributes.insert("id".to_string(), id);
        schema.classes.insert("Thing".to_string(), thing);

        let data: serde_norway::Value = serde_norway::from_str("widgets:\n  - id: w1\n").unwrap();
        let violations = validate_instance_data(&schema, &data);
        assert!(
            violations.iter().any(|v| matches!(
                &v.kind,
                ViolationKind::NoRootMatched { candidates }
                    if candidates.contains(&"Enterprise".to_string())
                        && candidates.contains(&"ProviderCatalog".to_string())
            )),
            "the violation names both candidate roots; got: {violations:?}"
        );
    }

    #[test]
    fn data_matching_one_of_several_roots_validates_clean() {
        let mut schema = SchemaDefinition::new("estate");
        schema.default_range = Some("string".to_string());
        for (name, slot_name) in [
            ("Enterprise", "deployments"),
            ("ProviderCatalog", "providers"),
        ] {
            let mut root = ClassDefinition::new(name);
            root.tree_root = true;
            let mut slot = SlotDefinition::new(slot_name);
            slot.range = Some("Thing".to_string());
            slot.multivalued = Some(true);
            slot.inlined_as_list = Some(true);
            root.attributes.insert(slot_name.to_string(), slot);
            schema.classes.insert(name.to_string(), root);
        }
        let mut thing = ClassDefinition::new("Thing");
        let mut id = SlotDefinition::new("id");
        id.identifier = true;
        thing.attributes.insert("id".to_string(), id);
        schema.classes.insert("Thing".to_string(), thing);

        let data: serde_norway::Value =
            serde_norway::from_str("providers:\n  - id: aws\n").unwrap();
        assert!(
            validate_instance_data(&schema, &data).is_empty(),
            "a file that names one root's collections conforms; got: {:?}",
            validate_instance_data(&schema, &data)
        );
    }

    #[test]
    fn a_cross_graph_reference_is_not_reported_as_dangling() {
        // The whole point of slice 2: a record may point into another graph.
        // Before this, such a target was either an error or a bare string.
        let mut schema = union_schema();
        schema.prefixes.insert(
            "catalog".to_string(),
            "https://example.org/catalog/".to_string(),
        );
        let d = data("states:\n  - {id: s1, qualifies: 'catalog:claim-7'}\n");
        let v = validate_instance_data(&schema, &d);
        assert!(
            v.is_empty(),
            "a CURIE against a declared prefix points outside by design; got: {v:?}"
        );
    }

    #[test]
    fn a_bare_id_naming_no_record_is_still_dangling() {
        // The exemption must not swallow the check it sits beside.
        let v = union_violations("states:\n  - {id: s1, qualifies: nope}\n");
        assert_eq!(v.len(), 1, "got: {v:?}");
        assert!(
            matches!(&v[0].kind, ViolationKind::DanglingReference(d) if d.target == "nope"),
            "got: {:?}",
            v[0].kind
        );
    }

    #[test]
    fn a_union_reference_outside_the_permitted_classes_is_a_violation() {
        let v =
            union_violations("states:\n  - {id: s1, qualifies: q1}\nquestions:\n  - {id: q1}\n");
        assert_eq!(
            v.len(),
            1,
            "a Question is neither a Claim nor a Method; got: {v:?}"
        );
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::ReferenceOutsideUnion { ranges, .. }
                    if ranges == &["Claim", "Method"]
            ),
            "the permitted classes are named; got: {}",
            v[0].detail()
        );
    }

    #[test]
    fn a_union_reference_to_a_permitted_class_conforms() {
        let v = union_violations("states:\n  - {id: s1, qualifies: c1}\nclaims:\n  - {id: c1}\n");
        assert!(v.is_empty(), "a Claim is a permitted branch; got: {v:?}");
    }

    #[test]
    fn a_union_reference_to_a_subclass_of_a_permitted_class_conforms() {
        let v =
            union_violations("states:\n  - {id: s1, qualifies: h1}\nhypotheses:\n  - {id: h1}\n");
        assert!(
            v.is_empty(),
            "Hypothesis is_a Claim, so it satisfies the Claim branch; got: {v:?}"
        );
    }

    #[test]
    fn a_reference_outside_a_single_class_range_is_a_violation() {
        let v = union_violations("notes:\n  - {id: n1, about: q1}\nquestions:\n  - {id: q1}\n");
        assert_eq!(
            v.into_iter().map(|v| v.kind).collect::<Vec<_>>(),
            [ViolationKind::ReferenceOutsideRange {
                class: "Note".to_string(),
                slot: "about".to_string(),
                target: "q1".to_string(),
                actual: "Question".to_string(),
                range: "Claim".to_string(),
            }],
            "a Question is not a Claim, as the slot's `sh:class` says"
        );
        assert_eq!(
            v_detail("notes:\n  - {id: n1, about: q1}\nquestions:\n  - {id: q1}\n"),
            ["slot `about` (class `Note`) references `q1`, a `Question`, which is not a `Claim`"],
        );
    }

    fn v_detail(yaml: &str) -> Vec<String> {
        union_violations(yaml)
            .iter()
            .map(Violation::detail)
            .collect()
    }

    /// A number with no fractional part, or one past the largest `i64`,
    /// cites a record named by an integer where the slot declares
    /// references, at a single class or a union, where one member named by
    /// an integer is enough. A slot that declares inlining takes no scalar,
    /// a record's id string included, at one class or a union, and a class
    /// with only a key takes no number. A quoted number does not cite such a
    /// record. The container and a record read alike. Each verdict is
    /// LinkML's (`conformance/probe_scalar_citations.py`) but two, recorded
    /// in `docs/linkml-coverage.md`: LinkML refuses a string at a key-only
    /// class, which panschema reads as a citation, and LinkML 1.12 reads an
    /// inlined union's branches as references, which its `main` branch no
    /// longer does.
    #[test]
    fn a_scalar_cites_a_record_only_where_the_slot_holds_references() {
        const STORE: &str = "\
name: t
default_range: string
slots:
  bin: {range: Bin}
  bins: {range: Bin, multivalued: true}
  stock: {range: Bin, multivalued: true, inlined_as_list: true}
  racks: {range: Shelf, multivalued: true, inlined_as_list: true}
  dshelves: {range: Shelf, multivalued: true, inlined: true}
  one: {range: Bin, inlined: true}
  sone: {range: Shelf, inlined: true}
  oneas: {range: Bin, inlined_as_list: true}
  tag: {range: Tag}
  can: {range: Can}
  mix: {any_of: [{range: Shelf}, {range: Bin}]}
  mixes: {multivalued: true, any_of: [{range: Shelf}, {range: Bin}]}
  mixstock: {multivalued: true, inlined_as_list: true, any_of: [{range: Shelf}, {range: Bin}]}
  mixone: {inlined: true, any_of: [{range: Shelf}, {range: Bin}]}
  pick: {any_of: [{range: Bin}, {range: Box}]}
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
  Holder:
    attributes:
      id: {identifier: true}
    slots: [bin, bins, stock, racks, dshelves, one, sone, oneas, can, tag, mix, mixes, mixstock, mixone, pick]
  Store:
    tree_root: true
    attributes:
      bin_records: {range: Bin, multivalued: true, inlined_as_list: true}
      box_records: {range: Box, multivalued: true, inlined_as_list: true}
      shelf_records: {range: Shelf, multivalued: true, inlined_as_list: true}
      holders: {range: Holder, multivalued: true, inlined_as_list: true}
      tag_records: {range: Tag, multivalued: true, inlined_as_list: true}
    slots: [bin, bins, stock, racks, dshelves, one, sone, oneas, can, tag, mix, mixes, mixstock, mixone, pick]
";
        let schema: SchemaDefinition = serde_norway::from_str(STORE).expect("schema");
        let base = "bin_records:\n  - number: 42\n  - number: 9223372036854775808\n\
                    box_records:\n  - code: 7\nshelf_records:\n  - id: s1\n\
                    tag_records:\n  - label: t1\n";
        let shape = kind::VALUE_SHAPE_OUTSIDE_RANGE;
        let unusable = kind::UNUSABLE_COLLECTION_ENTRY;
        // Each field, with what `verify` reports on the container and on a
        // holder; an empty list is LinkML's acceptance.
        type Found<'a> = Vec<(&'a str, &'a str)>;
        let cases: [(&str, Found, Found); 23] = [
            ("bin: 42", vec![], vec![]),
            ("bin: '42'", vec![(DATASET, shape)], vec![("h1", shape)]),
            ("bin: 42.0", vec![], vec![]),
            ("bins: [42.0]", vec![], vec![]),
            ("bin: 42.5", vec![(DATASET, shape)], vec![("h1", shape)]),
            ("bin: 9223372036854775808", vec![], vec![]),
            (
                "stock: [42]",
                vec![("stock", unusable)],
                vec![("h1", unusable)],
            ),
            (
                "racks: [s1]",
                vec![("racks", unusable)],
                vec![("h1", unusable)],
            ),
            (
                "dshelves: [s1]",
                vec![("dshelves", unusable)],
                vec![("h1", unusable)],
            ),
            ("one: 42", vec![("one", unusable)], vec![("h1", unusable)]),
            ("sone: s1", vec![("sone", unusable)], vec![("h1", unusable)]),
            (
                "oneas: 42",
                vec![("oneas", unusable)],
                vec![("h1", unusable)],
            ),
            ("can: 5", vec![(DATASET, shape)], vec![("h1", shape)]),
            // LinkML refuses a string here too; panschema still reads one
            // at a slot ranged on a key-only class, declaring no inlining,
            // as a citation.
            ("tag: t1", vec![], vec![]),
            ("mix: 42", vec![], vec![]),
            ("mixes: [s1, 42]", vec![], vec![]),
            // LinkML 1.12 accepts these four and its `main` branch refuses
            // them; panschema reads a union by the slot's declaration.
            (
                "mixstock: [s1]",
                vec![("mixstock", unusable)],
                vec![("h1", unusable)],
            ),
            (
                "mixstock: [42]",
                vec![("mixstock", unusable)],
                vec![("h1", unusable)],
            ),
            (
                "mixone: s1",
                vec![("mixone", unusable)],
                vec![("h1", unusable)],
            ),
            (
                "mixone: 42",
                vec![("mixone", unusable)],
                vec![("h1", unusable)],
            ),
            (
                "mixone: true",
                vec![("mixone", unusable)],
                vec![("h1", unusable)],
            ),
            ("pick: 7", vec![], vec![]),
            ("pick: '7'", vec![(DATASET, shape)], vec![("h1", shape)]),
        ];
        for (field, on_container, on_holder) in cases {
            for (yaml, want) in [
                (format!("{base}{field}\n"), on_container),
                (
                    format!("{base}holders:\n  - id: h1\n    {field}\n"),
                    on_holder,
                ),
            ] {
                let violations = validate_instance_data(&schema, &data(&yaml));
                let got: Vec<(&str, &str)> = violations
                    .iter()
                    .map(|v| (v.record.as_str(), Finding::kind(v)))
                    .collect();
                assert_eq!(got, want, "for:\n{yaml}got: {violations:?}");
            }
        }
    }

    /// The loader reads a reference wherever the OWL declares the slot an
    /// object property: where its binding range is a class, or it has none
    /// and its branches name only classes, a default range beside a union
    /// left out. A record whose identifier is an integer is cited by one.
    /// A class branch beside the range is met by the record's class, as its
    /// `sh:class` member asks, and any other branch by the value citing the
    /// record, as written: a quoted `'7'` is a string, which a record whose
    /// identifier is an integer is not cited by. A record whose class takes
    /// a mixin is a record of the mixin, as the OWL's `rdfs:subClassOf`
    /// says. The verdicts at `numbered`, `lettered`, `ticket`, and `counted`
    /// are the ones `conformance/probe_property_shapes.py` records from
    /// LinkML; the class checks are panschema's own.
    #[test]
    fn a_slot_holds_references_wherever_it_binds_a_class() {
        let v = union_violations(
            "claims:\n  - {id: c1}\n  - {id: x1}\nquestions:\n  - {id: q1}\n\
             tags:\n  - {id: t1, qualifies: c1}\n  - {id: t2, qualifies: q1}\n  - {id: t3, qualifies: zz}\n\
             notes:\n  - {id: n1, boxed: c1}\n  - {id: n2, boxed: q1}\n\
             \x20 - {id: n3, numbered: c1}\n  - {id: n4, lettered: c1}\n  - {id: n5, lettered: x1}\n\
             \x20 - {id: n6, counted: 7}\n  - {id: n7, ticket: 7}\n  - {id: n8, ticket: 8}\n\
             \x20 - {id: n9, parceled: c1}\n  - {id: n10, drawn: s1}\n  - {id: n11, filed: c1}\n\
             \x20 - {id: n12, authored: p1}\n  - {id: n13, signed: p1}\n  - {id: n14, authored: c1}\n\
             \x20 - {id: n15, ticket: '7'}\n  - {id: n16, counted: '7'}\n\
             tickets:\n  - {id: 7}\nsquares:\n  - {id: s1}\npersons:\n  - {id: p1}\n",
        );
        let mut found: Vec<_> = v
            .iter()
            .map(|v| (v.record.clone(), v.kind.kind()))
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                ("n11".to_string(), kind::REFERENCE_OUTSIDE_UNION),
                ("n14".to_string(), kind::REFERENCE_OUTSIDE_RANGE),
                ("n15".to_string(), kind::VALUE_SHAPE_OUTSIDE_RANGE),
                ("n16".to_string(), kind::VALUE_SHAPE_OUTSIDE_RANGE),
                ("n2".to_string(), kind::REFERENCE_OUTSIDE_RANGE),
                ("n3".to_string(), kind::SCALAR_KIND_OUTSIDE_RANGE),
                ("n4".to_string(), kind::VALUE_OUTSIDE_UNION),
                ("n8".to_string(), kind::DANGLING_REFERENCE),
                ("n9".to_string(), kind::REFERENCE_OUTSIDE_UNION),
                ("t2".to_string(), kind::REFERENCE_OUTSIDE_UNION),
                ("t3".to_string(), kind::DANGLING_REFERENCE),
            ],
            "each value is a reference, checked against the class it binds and against \
             the union beside that class, a class branch by class and any other by the \
             value citing the record; got: {:?}",
            v.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    /// A value at a slot ranged on a custom type meets the nearest pattern:
    /// the slot's own, else the nearest type up the `typeof` chain that
    /// states one, as `conformance/probe_custom_types.py` records LinkML's
    /// validator reading it. A union branch ranged on a type reads it alike.
    #[test]
    fn a_custom_type_s_pattern_binds_unless_a_nearer_one_replaces_it() {
        let mut schema: SchemaDefinition = serde_norway::from_str(
            "
id: https://example.org/t
name: t
default_range: Zip
types:
  Zip: {typeof: string, pattern: '^[0-9]{5}$'}
  LocalZip: {typeof: Zip, pattern: '^9'}
  PlainZip: {typeof: Zip}
  Port: {typeof: integer, pattern: '^[0-9]{4}$'}
classes:
  Box:
    tree_root: true
    attributes:
      widgets: {range: Widget, multivalued: true, inlined_as_list: true}
  Widget:
    attributes:
      id: {identifier: true, range: string}
      port: {range: Port}
      zip: {range: Zip}
      local: {range: LocalZip}
      plain: {range: PlainZip}
      ones: {range: Zip, pattern: '^1'}
      either: {any_of: [{range: Zip}, {range: boolean}]}
      defaulted_beside_union: {any_of: [{range: string}, {range: integer}]}
      nested: {any_of: [{range: Zip, any_of: [{pattern: '^9'}, {pattern: '^1'}]}]}
      nested_kind: {any_of: [{range: Zip, any_of: [{range: integer}, {range: string}]}]}
    slot_usage:
      defaulted_beside_union: {range: Zip}
",
        )
        .expect("schema");
        crate::linkml_resolve::materialize_default_range(&mut schema);
        let v = validate_instance_data(
            &schema,
            &data(
                "widgets:
  - {id: w1, zip: '12345', local: '91234', plain: '12345', ones: '12345', either: '12345',
     port: 80}
  - {id: w2, zip: abc}
  - {id: w3, local: '12345'}
  - {id: w4, local: 9abc}
  - {id: w5, plain: abc}
  - {id: w6, ones: '23456'}
  - {id: w7, ones: 1abc}
  - {id: w8, either: abc}
  - {id: w9, defaulted_beside_union: abc}
  - {id: w10, nested: '91234'}
  - {id: w11, nested: 9abc}
  - {id: w12, nested_kind: 12345}
",
            ),
        );
        let found: Vec<_> = v
            .iter()
            .map(|v| (v.record.as_str(), v.kind.kind()))
            .collect();
        assert_eq!(
            found,
            [
                ("w11", kind::VALUE_OUTSIDE_UNION),
                ("w2", kind::PATTERN_MISMATCH),
                ("w3", kind::PATTERN_MISMATCH),
                ("w5", kind::PATTERN_MISMATCH),
                ("w6", kind::PATTERN_MISMATCH),
                ("w8", kind::VALUE_OUTSIDE_UNION),
            ],
            "got: {:?}",
            v.iter().map(ToString::to_string).collect::<Vec<_>>()
        );
        let stated_by: Vec<_> = v
            .iter()
            .filter_map(|v| match &v.kind {
                ViolationKind::PatternMismatch { of_type, .. } => {
                    Some((v.record.as_str(), of_type.as_deref()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            stated_by,
            [
                ("w2", Some("Zip")),
                ("w3", Some("LocalZip")),
                ("w5", Some("Zip")),
                ("w6", None)
            ],
            "a mismatch names the type whose pattern it is, and none for the slot's own"
        );
        assert!(
            v[1].to_string()
                .ends_with("does not match pattern `^[0-9]{5}$` of type `Zip`"),
            "got: {}",
            v[1]
        );
    }

    #[test]
    fn a_custom_type_s_bounds_bind_unless_a_nearer_one_replaces_them() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "
id: https://example.org/t
name: t
types:
  Small: {typeof: integer, minimum_value: 1, maximum_value: 10}
  Wider: {typeof: Small, maximum_value: 20}
classes:
  Box:
    tree_root: true
    attributes:
      widgets: {range: Widget, multivalued: true, inlined_as_list: true}
  Widget:
    attributes:
      id: {identifier: true, range: string}
      small: {range: Small}
      wider: {range: Wider}
      raised: {range: Small, maximum_value: 20}
      either: {any_of: [{range: Small}, {range: date}]}
",
        )
        .expect("schema");
        let v = validate_instance_data(
            &schema,
            &data(
                "widgets:
  - {id: w1, small: 5, wider: 15, raised: 15, either: 5}
  - {id: w2, small: 0}
  - {id: w3, small: 11}
  - {id: w4, wider: 0}
  - {id: w5, wider: 21}
  - {id: w6, raised: 0}
  - {id: w7, raised: 21}
  - {id: w8, either: 11}
  - {id: w9, either: 2024-01-01}
",
            ),
        );
        let found: Vec<_> = v
            .iter()
            .map(|v| (v.record.as_str(), v.kind.kind()))
            .collect();
        assert_eq!(
            found,
            [
                ("w2", kind::BELOW_MINIMUM),
                ("w3", kind::ABOVE_MAXIMUM),
                ("w4", kind::BELOW_MINIMUM),
                ("w5", kind::ABOVE_MAXIMUM),
                ("w6", kind::BELOW_MINIMUM),
                ("w7", kind::ABOVE_MAXIMUM),
                ("w8", kind::VALUE_OUTSIDE_UNION),
            ],
            "got: {:?}",
            v.iter().map(ToString::to_string).collect::<Vec<_>>()
        );
        let stated_by: Vec<_> = v
            .iter()
            .filter_map(|v| match &v.kind {
                ViolationKind::BelowMinimum { of_type, .. }
                | ViolationKind::AboveMaximum { of_type, .. } => {
                    Some((v.record.as_str(), of_type.as_deref()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            stated_by,
            [
                ("w2", Some("Small")),
                ("w3", Some("Small")),
                ("w4", Some("Small")),
                ("w5", Some("Wider")),
                ("w6", Some("Small")),
                ("w7", None),
            ],
            "a bound names the type that states it, and none for the slot's own"
        );
        let message = |record: &str| {
            v.iter()
                .find(|v| v.record == record)
                .map(ToString::to_string)
                .unwrap_or_default()
        };
        assert!(
            message("w2").contains("type `Small`'s minimum of 1"),
            "got: {}",
            message("w2")
        );
        assert!(
            message("w7").contains("its maximum of 20"),
            "got: {}",
            message("w7")
        );
    }

    #[test]
    fn an_is_a_cycle_does_not_hang_the_branch_check() {
        // Two classes naming each other as parent must terminate the ancestor
        // walk rather than spin.
        let v = union_violations("loops:\n  - {id: l1}\nstates:\n  - {id: s1, qualifies: l1}\n");
        assert_eq!(
            v.len(),
            1,
            "a Loop is neither a Claim nor a Method; got: {v:?}"
        );
    }

    #[test]
    fn a_dangling_union_reference_is_reported_once() {
        // The integrity pass already reports a target that names no record.
        // The branch check must not pile a second violation on top of it.
        let v = union_violations("states:\n  - {id: s1, qualifies: nope}\n");
        assert_eq!(v.len(), 1, "exactly one report for one problem; got: {v:?}");
        assert!(
            matches!(&v[0].kind, ViolationKind::DanglingReference(d) if d.target == "nope"),
            "got: {:?}",
            v[0].kind
        );
    }

    #[test]
    fn an_unusable_value_at_a_union_slot_names_the_permitted_classes() {
        let v = union_violations("states:\n  - {id: s1, qualifies: 42}\n");
        assert_eq!(v.len(), 1, "got: {v:?}");
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::ValueShapeOutsideRange { ranges, .. } if ranges == &["Claim", "Method"]
            ),
            "a range-kind mismatch at a union slot should name the members, not `?`; got: {:?}",
            v[0].kind
        );
    }

    /// `equals_string` on a multivalued slot means membership — at least
    /// one value equals — matching the `sh:hasValue` the SHACL projection
    /// emits for the same condition, so the two agree on when a rule
    /// fires. A second value must never disable the rule.
    #[test]
    fn a_multivalued_precondition_fires_on_membership() {
        let v = rule_violations(
            "questions:\n  - {id: q1, answer_kind: [closed-world-negative, attribution], \
             sources: [cited]}\n",
        );
        assert_eq!(
            v.len(),
            1,
            "the rule fires whichever other kinds ride along; got: {v:?}"
        );
        assert!(
            matches!(&v[0].kind, ViolationKind::RulePostconditionFailed { slot, .. } if slot == "unconnected_anchors"),
            "got: {:?}",
            v[0].kind
        );
        let single = rule_violations(
            "questions:\n  - {id: q1, answer_kind: [closed-world-negative], sources: []}\n",
        );
        assert_eq!(
            single.len(),
            1,
            "a single-element list fires the same way; got: {single:?}"
        );
        assert!(
            rule_violations(
                "questions:\n  - {id: q2, answer_kind: [attribution], sources: [cited]}\n"
            )
            .is_empty(),
            "a list without the value does not fire the rule"
        );
    }

    /// The same membership reading applies to a postcondition: the
    /// constraint demands the value be present among the slot's values,
    /// not that it be the only one.
    #[test]
    fn a_multivalued_postcondition_equals_holds_on_membership() {
        assert!(
            rule_violations(
                "questions:\n  - {id: q1, answer_kind: [attribution], sources: [cited, reviewed]}\n"
            )
            .is_empty(),
            "the required value among others conforms"
        );
        let v = rule_violations(
            "questions:\n  - {id: q1, answer_kind: [attribution], sources: [reviewed]}\n",
        );
        assert_eq!(v.len(), 1, "a list missing the value violates; got: {v:?}");
    }

    /// An equals condition on an absent slot is unmet, never vacuously
    /// met: `sh:hasValue` requires at least one value, and "when status is
    /// actual" cannot hold for a record with no status at all.
    #[test]
    fn an_equals_precondition_on_an_absent_slot_does_not_fire() {
        assert!(
            rule_violations("deployments:\n  - {id: d1}\n").is_empty(),
            "no status value means the precondition is unmet"
        );
    }

    /// The equals failure message counts and shows what the slot actually
    /// holds: a slot populated with references is not "has no value" —
    /// its values simply never equal a literal constant.
    #[test]
    fn equals_failure_counts_references_as_the_values_they_are() {
        let one_ref = [InstanceValue::Reference {
            target: "r1".to_string(),
            held: false,
            written: ValueShape::String,
        }];
        assert_eq!(
            equals_failure(&one_ref, "`cited`"),
            "is `r1`, but must equal `cited`"
        );
        let two = [
            InstanceValue::Reference {
                target: "r1".to_string(),
                held: false,
                written: ValueShape::String,
            },
            InstanceValue::Scalar(ScalarValue::String("reviewed".to_string())),
        ];
        assert_eq!(
            equals_failure(&two, "`cited`"),
            "none of its 2 values equals `cited`"
        );
        assert_eq!(
            equals_failure(&[], "`cited`"),
            "has no value, but must equal `cited`"
        );
    }

    /// `equals_string` compares display forms, so a non-string scalar
    /// satisfies a string constant that spells it — `42` has value `"42"`.
    #[test]
    fn an_equals_string_constant_matches_a_non_string_scalars_spelling() {
        let cond = SlotCondition {
            equals_string: Some("42".to_string()),
            ..Default::default()
        };
        let held = [InstanceValue::Scalar(ScalarValue::Integer(42))];
        assert_eq!(slot_condition_failure(&cond, &held), None);
        let other = [InstanceValue::Scalar(ScalarValue::Integer(7))];
        assert!(slot_condition_failure(&cond, &other).is_some());
    }

    /// `equals_number` follows the same number semantics the containment
    /// check uses: a NaN constant is satisfied by a NaN value, matching
    /// `values_match` rather than IEEE comparison.
    #[test]
    fn an_equals_number_nan_constant_is_satisfied_by_a_nan_value() {
        let cond = SlotCondition {
            equals_number: Some(f64::NAN),
            ..Default::default()
        };
        let held = [InstanceValue::Scalar(ScalarValue::Float(f64::NAN))];
        assert_eq!(
            slot_condition_failure(&cond, &held),
            None,
            "the exact required value is present"
        );
        let other = [InstanceValue::Scalar(ScalarValue::Float(1.0))];
        assert!(
            slot_condition_failure(&cond, &other).is_some(),
            "a finite value does not satisfy a NaN constant"
        );
    }

    #[test]
    fn a_postcondition_value_presence_absent_forbids_a_value() {
        let v =
            rule_violations("shipments:\n  - {id: p1, status: open, cancelled_on: 2026-01-01}\n");
        assert_eq!(
            v.len(),
            1,
            "an open shipment must not be cancelled; got: {v:?}"
        );
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::RulePostconditionFailed {
                    failure: SlotConditionFailure::MustBeAbsent,
                    ..
                }
            ),
            "got: {:?}",
            v[0].kind
        );
        assert!(
            rule_violations("shipments:\n  - {id: p1, status: open}\n").is_empty(),
            "absent satisfies ABSENT"
        );
    }

    #[test]
    fn a_postcondition_equals_number_is_enforced() {
        assert!(
            rule_violations("shipments:\n  - {id: p1, status: express, weight: 5}\n").is_empty(),
            "the exact value satisfies equals_number"
        );
        let v = rule_violations("shipments:\n  - {id: p1, status: express, weight: 6}\n");
        assert_eq!(v.len(), 1, "got: {v:?}");
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::RulePostconditionFailed { failure: SlotConditionFailure::NotEqualNumber { expected, .. }, .. } if *expected == 5.0
            ),
            "got: {:?}",
            v[0].kind
        );
    }

    #[test]
    fn a_postcondition_cardinality_is_enforced_at_both_bounds() {
        // The boundary counts conform; one either side does not.
        for n in [2, 3] {
            let items = (0..n)
                .map(|i| format!("i{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            assert!(
                rule_violations(&format!(
                    "batches:\n  - {{id: b1, kind: bulk, items: [{items}]}}\n"
                ))
                .is_empty(),
                "{n} items is within two-to-three"
            );
        }
        let v = rule_violations("batches:\n  - {id: b1, kind: bulk, items: [i0]}\n");
        assert_eq!(v.len(), 1, "got: {v:?}");
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::RulePostconditionFailed {
                    failure: SlotConditionFailure::FewerThanMinimum { .. },
                    ..
                }
            ),
            "got: {:?}",
            v[0].kind
        );
        let v = rule_violations("batches:\n  - {id: b1, kind: bulk, items: [i0, i1, i2, i3]}\n");
        assert_eq!(v.len(), 1, "got: {v:?}");
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::RulePostconditionFailed {
                    failure: SlotConditionFailure::MoreThanMaximum { .. },
                    ..
                }
            ),
            "got: {:?}",
            v[0].kind
        );
    }

    #[test]
    fn a_postcondition_pattern_is_enforced() {
        assert!(
            rule_violations("batches:\n  - {id: b1, kind: coded, code: B-12}\n").is_empty(),
            "a matching code conforms"
        );
        let v = rule_violations("batches:\n  - {id: b1, kind: coded, code: X-1}\n");
        assert_eq!(v.len(), 1, "got: {v:?}");
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::RulePostconditionFailed {
                    failure: SlotConditionFailure::PatternMismatch { .. },
                    ..
                }
            ),
            "got: {:?}",
            v[0].kind
        );
    }

    #[test]
    fn a_postcondition_with_only_a_minimum_still_bounds_the_value() {
        // A one-sided bound must be checked; the value exactly on the floor
        // conforms, and one below it does not.
        assert!(
            rule_violations("batches:\n  - {id: b1, kind: scored, score: 10}\n").is_empty(),
            "a value exactly on the floor conforms"
        );
        let v = rule_violations("batches:\n  - {id: b1, kind: scored, score: 9}\n");
        assert_eq!(v.len(), 1, "got: {v:?}");
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::RulePostconditionFailed {
                    failure: SlotConditionFailure::BelowMinimum { .. },
                    ..
                }
            ),
            "got: {:?}",
            v[0].kind
        );
    }

    #[test]
    fn condition_set_alternatives_gate_a_rule_on_either_side() {
        // `any_of` over whole condition sets, on both halves of the rule:
        // either tier fires it, and either named party satisfies it.
        for tier in ["gold", "platinum"] {
            let v = rule_violations(&format!("tickets:\n  - {{id: t1, tier: {tier}}}\n"));
            assert_eq!(v.len(), 1, "`{tier}` fires the rule; got: {v:?}");
            assert_eq!(
                v[0].kind.rule_label().as_deref(),
                Some("an escalated tier names someone")
            );
            assert!(
                v[0].detail()
                    .contains("satisfies none of its postcondition alternatives"),
                "got: {}",
                v[0].detail()
            );
        }
        assert!(
            rule_violations("tickets:\n  - {id: t1, tier: bronze}\n").is_empty(),
            "a tier matching no alternative leaves the rule dormant"
        );
        for named in ["owner: pat", "escalated_to: sam"] {
            assert!(
                rule_violations(&format!("tickets:\n  - {{id: t1, tier: gold, {named}}}\n"))
                    .is_empty(),
                "`{named}` satisfies one postcondition alternative"
            );
        }
    }

    /// The clause a rule failure renders to is what `verify` prints after
    /// "slot `x` ", so the wording is the contract here, one clause per
    /// variant.
    #[test]
    fn slot_condition_failures_render_their_clauses() {
        let one = vec![InstanceValue::Scalar(ScalarValue::Integer(4))];
        let cases = [
            (
                SlotConditionFailure::RequiredAbsent,
                "is required but absent",
            ),
            (
                SlotConditionFailure::MustBePresent,
                "must have a value but is absent",
            ),
            (
                SlotConditionFailure::MustBeAbsent,
                "must be absent but has a value",
            ),
            (
                SlotConditionFailure::FewerThanMinimum {
                    count: 1,
                    minimum: 2,
                },
                "has 1 value(s), fewer than the required minimum of 2",
            ),
            (
                SlotConditionFailure::MoreThanMaximum {
                    count: 4,
                    maximum: 3,
                },
                "has 4 value(s), more than the permitted maximum of 3",
            ),
            (
                SlotConditionFailure::NoAlternativeSatisfied,
                "satisfies none of the permitted alternatives",
            ),
            (
                SlotConditionFailure::NotEqualString {
                    expected: "x".into(),
                    values: vec![],
                },
                "has no value, but must equal `x`",
            ),
            (
                SlotConditionFailure::NotEqualNumber {
                    expected: 5.0,
                    values: one.clone(),
                },
                "is `4`, but must equal 5",
            ),
            (
                SlotConditionFailure::NotEqualNumber {
                    expected: 5.0,
                    values: vec![one[0].clone(), one[0].clone()],
                },
                "none of its 2 values equals 5",
            ),
            (
                SlotConditionFailure::NotNumeric {
                    value: ScalarValue::String("hi".into()),
                },
                "value `hi` is not numeric, but a bound is required",
            ),
            (
                SlotConditionFailure::BelowMinimum {
                    value: 0.5,
                    minimum: 1.0,
                },
                "value 0.5 is below the required minimum of 1",
            ),
            (
                SlotConditionFailure::AboveMaximum {
                    value: 9.0,
                    maximum: 5.0,
                },
                "value 9 is above the required maximum of 5",
            ),
            (
                SlotConditionFailure::PatternMismatch {
                    value: "X-1".into(),
                    pattern: "^B".into(),
                },
                "value `X-1` does not match required pattern `^B`",
            ),
            (
                SlotConditionFailure::InvalidPattern {
                    pattern: "[".into(),
                },
                "is constrained by an invalid pattern `[`",
            ),
        ];
        for (failure, clause) in cases {
            assert_eq!(failure.detail(), clause, "for {failure:?}");
        }
    }

    #[test]
    fn an_untitled_rule_is_named_by_its_position() {
        let v = rule_violations("deployments:\n  - id: d1\n    status: actual\n");
        assert!(
            v.iter().all(|x| matches!(
                &x.kind,
                ViolationKind::RulePostconditionFailed { rule_title: Some(title), .. }
                    if title == "actual deployments are bound"
            )),
            "a titled rule is named by its title; got: {v:?}"
        );
        let mut schema = rule_schema();
        schema
            .classes
            .get_mut("Deployment")
            .expect("Deployment")
            .rules[0]
            .title = None;
        let d = data("deployments:\n  - id: d1\n    status: actual\n");
        let v = validate_instance_data(&schema, &d);
        assert!(
            v.iter().all(|x| x.detail().contains("rule `#1`")),
            "an untitled rule falls back to its 1-based position; got: {v:?}"
        );
    }

    /// A gap whose defective base came from a containing record names
    /// that record, sending the author to the line that must change.
    #[test]
    fn an_expansion_gap_names_the_containing_record_that_supplied_the_base() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/cqa\nname: cqa\ndefault_range: string\nclasses:\n  \
             Bench:\n    tree_root: true\n    slots: [id, target_schema, questions]\n  \
             Question:\n    slots: [id, expected_anchors]\n  DomainRecord:\n    slots: \
             [id]\nslots:\n  id: {identifier: true}\n  target_schema: {range: uri}\n  \
             questions: {range: Question, multivalued: true, inlined_as_list: true}\n  expected_anchors:\n    range: \
             DomainRecord\n    multivalued: true\n    annotations:\n      expand_against: \
             target_schema\n",
        )
        .expect("schema");
        let data: serde_norway::Value = serde_norway::from_str(
            "id: b1\ntarget_schema: [https://a.example/, https://b.example/]\nquestions:\n  - \
             id: q1\n    expected_anchors: [cabernet]\n",
        )
        .expect("data");
        let v = validate_instance_data(&schema, &data);
        assert!(
            v.iter().any(|x| x.record == "q1"
                && x.detail()
                    .contains("the containing record `b1` supplies a list")),
            "the finding names the supplying record; got: {v:?}"
        );
    }

    #[test]
    fn a_precondition_any_of_fires_on_either_alternative() {
        // `approved` and `rejected` both trigger the rule; `pending` does not.
        for verdict in ["approved", "rejected"] {
            let v = rule_violations(&format!(
                "reviews:\n  - id: r1\n    verdict: {verdict}\n    score: 3\n"
            ));
            assert_eq!(
                v.len(),
                1,
                "`{verdict}` should fire the rule, leaving approved_by absent; got: {v:?}"
            );
            assert!(
                matches!(
                    &v[0].kind,
                    ViolationKind::RulePostconditionFailed {
                        slot,
                        failure: SlotConditionFailure::MustBePresent | SlotConditionFailure::RequiredAbsent,
                        ..
                    } if slot == "approved_by"
                ),
                "got: {:?}",
                v[0].kind
            );
        }
        let v = rule_violations("reviews:\n  - id: r1\n    verdict: pending\n");
        assert!(
            v.is_empty(),
            "`pending` matches neither alternative, so the rule stays dormant; got: {v:?}"
        );
    }

    #[test]
    fn a_postcondition_value_presence_and_bounds_are_enforced() {
        let v = rule_violations(
            "reviews:\n  - id: r1\n    verdict: approved\n    approved_by: pat\n    score: 9\n",
        );
        assert_eq!(v.len(), 1, "score 9 exceeds the rule's maximum; got: {v:?}");
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::RulePostconditionFailed {
                    failure: SlotConditionFailure::AboveMaximum { .. },
                    ..
                }
            ),
            "got: {:?}",
            v[0].kind
        );

        let v = rule_violations(
            "reviews:\n  - id: r1\n    verdict: approved\n    approved_by: pat\n    score: 0\n",
        );
        assert_eq!(
            v.len(),
            1,
            "score 0 is below the rule's minimum; got: {v:?}"
        );
        assert!(
            matches!(
                &v[0].kind,
                ViolationKind::RulePostconditionFailed {
                    failure: SlotConditionFailure::BelowMinimum { .. },
                    ..
                }
            ),
            "got: {:?}",
            v[0].kind
        );

        // Both boundary values conform: the bounds are inclusive.
        for score in [1, 3, 5] {
            let v = rule_violations(&format!(
                "reviews:\n  - id: r1\n    verdict: approved\n    approved_by: pat\n    score: {score}\n"
            ));
            assert!(v.is_empty(), "score {score} is within 1..=5; got: {v:?}");
        }
    }

    #[test]
    fn a_record_whose_precondition_does_not_hold_is_left_alone() {
        // The whole point of a conditional requirement: a planned deployment
        // may omit the bindings an actual one must carry.
        let v = rule_violations("deployments:\n  - id: d1\n    status: planned\n");
        assert!(
            v.is_empty(),
            "the precondition does not match, so the rule does not apply; got: {v:?}"
        );
    }

    /// The shelved shape the instance model's own tests build from, read from
    /// the same file so the two crates verify one schema.
    const SHELVED_SCHEMA: &str = include_str!("../tests/fixtures/shelved.yaml");

    const VESSEL_UNION_SCHEMA: &str = "\
name: Estate
default_range: string
classes:
  Root:
    tree_root: true
    attributes:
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
    fn a_container_with_no_identifier_has_its_own_fields_checked() {
        // The schema and cases of `conformance/probe_vessel_fields.py`,
        // each with LinkML's verdict, and a dangling id, which LinkML does
        // not check.
        const DEPOT: &str = "\
name: Estate
default_range: string
classes:
  Depot:
    tree_root: true
    attributes:
      title: {required: true}
      notes: {multivalued: true}
      count: {range: integer}
      shelves: {range: Shelf, multivalued: true, inlined_as_list: true, required: true}
      pick: {any_of: [{range: Shelf}, {range: Crate}]}
      either: {any_of: [{range: Shelf}, {range: Crate}, {range: integer}]}
      one: {any_of: [{range: Shelf}, {range: integer}]}
      many: {multivalued: true, any_of: [{range: Shelf}, {range: integer}]}
      featured: {range: Shelf}
      mixed_many: {multivalued: true, any_of: [{range: Shelf}, {range: Crate}, {range: integer}]}
      stock: {range: Bin, multivalued: true, inlined_as_list: true}
      bin: {range: Bin}
      bins: {range: Bin, multivalued: true}
  Bin:
    attributes:
      number: {identifier: true, range: integer}
  Shelf:
    attributes:
      id: {identifier: true}
  Crate:
    attributes:
      id: {identifier: true}
      weight: {range: integer}
";
        let schema: SchemaDefinition = serde_norway::from_str(DEPOT).expect("schema");
        let base = "title: T\nshelves:\n  - id: s1\n";
        let stocked = format!("{base}stock:\n  - number: 42\n");
        let cases: [(String, Vec<(&str, &str)>); 27] = [
            (
                format!("{base}notes: north\n"),
                vec![(DATASET, kind::VALUE_NOT_A_LIST)],
            ),
            (
                format!("{base}featured: [s1]\n"),
                vec![(DATASET, kind::VALUE_SHAPE_OUTSIDE_RANGE)],
            ),
            (
                format!("{base}pick: [s1]\n"),
                vec![(DATASET, kind::VALUE_SHAPE_OUTSIDE_RANGE)],
            ),
            (
                "title: T\nshelves: [[{id: s1}]]\n".to_string(),
                vec![("shelves", kind::UNUSABLE_COLLECTION_ENTRY)],
            ),
            (base.to_string(), vec![]),
            (format!("{base}pick: s1\n"), vec![]),
            (format!("{base}either: 42\n"), vec![]),
            (format!("{base}one: 42\n"), vec![]),
            (format!("{base}many: [1, 2]\n"), vec![]),
            (
                format!("{base}pick: {{id: c1, weight: 2}}\n"),
                vec![(DATASET, kind::UNDECLARED_INLINING)],
            ),
            // `linkml-validate` accepts the empty list and the runtime
            // refuses it; `verify` reads it as the runtime does, as on a
            // record.
            (
                "title: T\nshelves: []\n".to_string(),
                vec![(DATASET, kind::REQUIRED_SLOT_ABSENT)],
            ),
            (
                format!("{base}pick: s9\n"),
                vec![(DATASET, kind::DANGLING_REFERENCE)],
            ),
            (
                "title: T\nshelves: 7\n".to_string(),
                vec![(DATASET, kind::VALUE_NOT_A_LIST)],
            ),
            (
                "title: T\nshelves: [7]\n".to_string(),
                vec![("shelves", kind::UNUSABLE_COLLECTION_ENTRY)],
            ),
            (
                format!("{base}notes: [north, null]\n"),
                vec![(DATASET, kind::VALUE_SHAPE_OUTSIDE_RANGE)],
            ),
            (
                format!("{base}notes: {{a: 1}}\n"),
                vec![(DATASET, kind::VALUE_NOT_A_LIST)],
            ),
            (
                format!("{base}mixed_many: {{id: s2}}\n"),
                vec![(DATASET, kind::VALUE_NOT_A_LIST)],
            ),
            (
                format!("{base}count: abc\n"),
                vec![(DATASET, kind::SCALAR_KIND_OUTSIDE_RANGE)],
            ),
            (
                format!("{base}extra: 1\n"),
                vec![(DATASET, kind::UNDECLARED_FIELD)],
            ),
            (
                format!("{base}pick: 42\n"),
                vec![(DATASET, kind::VALUE_SHAPE_OUTSIDE_RANGE)],
            ),
            (
                base.replace("title: T\n", ""),
                vec![(DATASET, kind::REQUIRED_SLOT_ABSENT)],
            ),
            (
                format!("{base}featured: true\n"),
                vec![(DATASET, kind::VALUE_SHAPE_OUTSIDE_RANGE)],
            ),
            (
                format!("{base}featured: 7\n"),
                vec![(DATASET, kind::VALUE_SHAPE_OUTSIDE_RANGE)],
            ),
            (format!("{stocked}bin: 42\n"), vec![]),
            (
                format!("{stocked}bin: '42'\n"),
                vec![(DATASET, kind::VALUE_SHAPE_OUTSIDE_RANGE)],
            ),
            (format!("{stocked}bins: [42]\n"), vec![]),
            (
                format!("{stocked}bins: ['42']\n"),
                vec![(DATASET, kind::VALUE_SHAPE_OUTSIDE_RANGE)],
            ),
        ];
        for (yaml, want) in cases {
            let violations = validate_instance_data(&schema, &data(&yaml));
            let got: Vec<(&str, &str)> = violations
                .iter()
                .map(|v| (v.record.as_str(), Finding::kind(v)))
                .collect();
            assert_eq!(got, want, "for:\n{yaml}got: {violations:?}");
        }
        let identified: SchemaDefinition = serde_norway::from_str(
            &DEPOT.replace("      title:", "      id: {identifier: true}\n      title:"),
        )
        .expect("schema");
        assert_eq!(
            validate_instance_data(&identified, &data(base)),
            vec![Violation {
                record: DATASET.to_string(),
                kind: ViolationKind::RequiredSlotAbsent {
                    class: "Depot".to_string(),
                    slot: "id".to_string(),
                },
            }],
            "a container leaving its declared identifier out"
        );
        assert_eq!(
            validate_instance_data(&identified, &data("id: d1\ntitle: T\nshelves: [7]\n"))
                .iter()
                .map(Finding::kind)
                .collect::<Vec<_>>(),
            vec![kind::UNUSABLE_COLLECTION_ENTRY],
            "a required collection whose entries are unusable is authored, on a container \
             with an id too"
        );
        let bounded: SchemaDefinition = serde_norway::from_str(&DEPOT.replace(
            "      featured: {range: Shelf}",
            "      featured: {range: Shelf}\n      crates: {range: Crate, multivalued: true, \
             inlined_as_list: true, minimum_cardinality: 2}",
        ))
        .expect("schema");
        // The minimum-count cases of `conformance/probe_value_arity.py`:
        // an entry that cannot be read still counts as an entry, and one
        // value where the list belongs is no list to count.
        for (crates, want) in [
            ("7", vec![(DATASET, kind::VALUE_NOT_A_LIST)]),
            (
                "[7]",
                vec![
                    (DATASET, kind::FEWER_VALUES_THAN_MINIMUM),
                    ("crates", kind::UNUSABLE_COLLECTION_ENTRY),
                ],
            ),
            (
                "[{id: c1}, 7]",
                vec![("crates", kind::UNUSABLE_COLLECTION_ENTRY)],
            ),
        ] {
            let violations =
                validate_instance_data(&bounded, &data(&format!("{base}crates: {crates}\n")));
            assert_eq!(
                records_and_kinds(&violations),
                want,
                "crates: {crates}; got: {violations:?}"
            );
        }
        assert_eq!(
            validate_instance_data(
                &identified,
                &data(&format!("id: d1\n{base}one: 42\nmany: [1, 2]\n"))
            ),
            vec![],
            "a number at a range of one class and integer is a literal there too"
        );
    }

    #[test]
    fn a_list_at_a_vessel_roots_single_valued_class_slot_is_one_shape_finding() {
        let schema: SchemaDefinition = serde_norway::from_str(&VESSEL_UNION_SCHEMA.replace(
            "      things:\n",
            "      featured:\n        range: Crate\n        inlined: true\n      pick:\n        \
             inlined: true\n        any_of:\n          - range: Shelf\n          - range: Crate\n      \
             things:\n",
        ))
        .expect("schema");
        for slot in ["featured", "pick"] {
            let data: serde_norway::Value =
                serde_norway::from_str(&format!("{slot}: [{{id: c1, weight: 2}}, null]\n"))
                    .expect("data");
            let violations =
                validate_instances(&schema, &InstanceSet::from_linkml_data(&schema, &data));
            assert_eq!(
                violations
                    .iter()
                    .map(|v| (v.record.as_str(), Finding::kind(v)))
                    .collect::<Vec<_>>(),
                vec![(DATASET, kind::VALUE_SHAPE_OUTSIDE_RANGE)],
                "the list at `{slot}` is reported once, whatever it holds; got: {:?}",
                violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
            );
            let absent: serde_norway::Value =
                serde_norway::from_str(&format!("{slot}: null\n")).expect("data");
            assert_eq!(
                validate_instances(&schema, &InstanceSet::from_linkml_data(&schema, &absent)),
                vec![],
                "`{slot}` set to null is absent"
            );
        }
    }

    #[test]
    fn a_vessel_rooted_union_collection_builds_and_reports_in_every_spelling() {
        let schema: SchemaDefinition = serde_norway::from_str(VESSEL_UNION_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("things:\n  - {id: s1, held: aisle-3}\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.instances.iter().any(|i| i.id == "s1"),
            "no container exists to hold it, but the record is data; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );

        let data: serde_norway::Value =
            serde_norway::from_str("things:\n  s1: {held: aisle-3}\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.instances.iter().any(|i| i.id == "s1"),
            "dict spelling loads for a vessel root too; got: {:?}",
            set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );

        let data: serde_norway::Value =
            serde_norway::from_str("things:\n  s1: {held: aisle-3}\n  a1: {}\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        assert!(
            set.unusable_collection_entries
                .iter()
                .any(|u| u.key.as_deref() == Some("a1")),
            "no container record exists, and the entry is still reported; got: {:?}",
            set.unusable_collection_entries
        );
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.iter().any(|v| matches!(
                &v.kind,
                ViolationKind::UnusableCollectionEntry(u) if u.key.as_deref() == Some("a1")
            )),
            "validation names the entry; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn an_ambiguous_simple_dict_entry_names_the_entry_and_the_ambiguity() {
        const TWIN_SCHEMA: &str = "\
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
          - range: Bin
  Shelf:
    attributes:
      id:
        identifier: true
      held:
        range: string
  Bin:
    attributes:
      id:
        identifier: true
      contents:
        range: string
";
        let schema: SchemaDefinition = serde_norway::from_str(TWIN_SCHEMA).expect("schema");
        let data: serde_norway::Value =
            serde_norway::from_str("id: est\nthings:\n  s9: aisle-4\n").expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let violations = validate_instances(&schema, &set);
        let about_s9: Vec<String> = violations
            .iter()
            .map(|v| v.to_string())
            .filter(|m| m.contains("s9"))
            .collect();
        assert!(
            !about_s9.is_empty(),
            "the entry is named; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
        assert!(
            about_s9.iter().any(|m| m.contains("more than one")),
            "ambiguity is the stated failure, not the value's kind; got: {about_s9:?}"
        );
    }

    #[test]
    fn a_non_string_field_key_is_reported_not_dropped() {
        let schema: SchemaDefinition = serde_norway::from_str(SHELVED_SCHEMA).expect("schema");
        // The record is restated identically (one entity, two spellings)
        // and carries both a quotable and an unquotable non-string key.
        let data: serde_norway::Value = serde_norway::from_str(
            "id: est\nshelves:\n  - {id: s1, 2024: oops, ~: nix}\n  - {id: s1, 2024: oops, ~: nix}\n",
        )
        .expect("data");
        let set = InstanceSet::from_linkml_data(&schema, &data);
        let quotable: Vec<_> = set
            .undeclared_fields
            .iter()
            .filter(|f| f.field == "2024")
            .collect();
        assert_eq!(
            quotable.len(),
            1,
            "one authored defect is one finding, however many restatements; got: {:?}",
            set.undeclared_fields
        );
        assert_eq!(quotable[0].record, "s1");
        assert_eq!(
            quotable[0].key_kind,
            Some(crate::instances::KeyKind::Quotable)
        );
        let violations = validate_instances(&schema, &set);
        assert!(
            violations.iter().any(|v| matches!(
                &v.kind,
                ViolationKind::UndeclaredField(f)
                    if f.field == "2024" && f.key_kind == Some(crate::instances::KeyKind::Quotable)
            )),
            "quoting fixes a scalar key; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
        assert!(
            violations.iter().any(|v| matches!(
                &v.kind,
                ViolationKind::UndeclaredField(f)
                    if f.field == "a null"
                        && f.key_kind == Some(crate::instances::KeyKind::Unquotable)
            )),
            "an unquotable key is reported as one, named by its kind; got: {:?}",
            violations.iter().map(|v| v.to_string()).collect::<Vec<_>>()
        );
        let listed: serde_norway::Value =
            serde_norway::from_str("id: est\nshelves:\n  - id: s1\n    ? [a, b]\n    : 1\n")
                .expect("data");
        assert_eq!(
            InstanceSet::from_linkml_data(&schema, &listed)
                .undeclared_fields
                .iter()
                .map(|f| (f.field.as_str(), f.key_kind))
                .collect::<Vec<_>>(),
            vec![("a list", Some(crate::instances::KeyKind::Unquotable))],
            "a list as a key is named by its shape"
        );
    }

    #[test]
    fn each_violation_says_its_kind_and_the_record_it_is_about() {
        use crate::instances::{
            ExpansionGap, ExpansionGapKind, UndeclaredField, UndeclaredInlining,
            UnusableCollectionEntry,
        };
        let class = || "Wine".to_string();
        let slot = || "name".to_string();
        let ranges = || vec!["Winery".to_string()];
        let text = |value: &str| ScalarValue::String(value.to_string());
        let kinds: Vec<(ViolationKind, &str)> = vec![
            (
                ViolationKind::RequiredSlotAbsent {
                    class: class(),
                    slot: slot(),
                },
                "conformance/required-slot-absent",
            ),
            (
                ViolationKind::FewerValuesThanMinimum {
                    class: class(),
                    slot: slot(),
                    count: 1,
                    minimum: 2,
                },
                "conformance/fewer-values-than-minimum",
            ),
            (
                ViolationKind::MoreValuesThanMaximum {
                    class: class(),
                    slot: slot(),
                    count: 4,
                    maximum: 3,
                },
                "conformance/more-values-than-maximum",
            ),
            (
                ViolationKind::DesignatorNamesAnotherClass {
                    class: class(),
                    slot: slot(),
                    value: "Winery".to_string(),
                },
                "conformance/designator-names-another-class",
            ),
            (
                ViolationKind::DesignatorNotAString {
                    class: class(),
                    slot: slot(),
                },
                "conformance/designator-not-a-string",
            ),
            (
                ViolationKind::InvalidPattern {
                    class: class(),
                    slot: slot(),
                    pattern: "(".to_string(),
                    of_type: None,
                },
                "conformance/invalid-pattern",
            ),
            (
                ViolationKind::ObjectNamesNoClassRange {
                    class: class(),
                    slot: slot(),
                    ranges: ranges(),
                },
                "conformance/object-names-no-class-range",
            ),
            (
                ViolationKind::ValueShapeOutsideRange {
                    class: class(),
                    slot: slot(),
                    shape: "an object".to_string(),
                    ranges: ranges(),
                },
                "conformance/value-shape-outside-range",
            ),
            (
                ViolationKind::ValueNotAList {
                    class: class(),
                    slot: slot(),
                },
                "conformance/value-not-a-list",
            ),
            (
                ViolationKind::ReferenceOutsideRange {
                    class: class(),
                    slot: slot(),
                    target: "w1".to_string(),
                    actual: "Wine".to_string(),
                    range: "Winery".to_string(),
                },
                "conformance/reference-outside-range",
            ),
            (
                ViolationKind::ReferenceOutsideUnion {
                    class: class(),
                    slot: slot(),
                    target: "w1".to_string(),
                    actual: "Wine".to_string(),
                    ranges: ranges(),
                },
                "conformance/reference-outside-union",
            ),
            (
                ViolationKind::ScalarKindOutsideRange {
                    class: class(),
                    slot: slot(),
                    value: text("ten"),
                    ranges: vec!["integer".to_string()],
                    primitives: vec!["integer".to_string()],
                },
                "conformance/scalar-kind-outside-range",
            ),
            (
                ViolationKind::ValueOutsideUnion {
                    class: class(),
                    slot: slot(),
                    value: text("ten"),
                    branches: vec!["`string` matching `^x`".to_string()],
                },
                "conformance/value-outside-union",
            ),
            (
                ViolationKind::NotAPermissibleValue {
                    class: class(),
                    slot: slot(),
                    value: text("mauve"),
                    enum_name: "Color".to_string(),
                },
                "conformance/not-a-permissible-value",
            ),
            (
                ViolationKind::PatternMismatch {
                    class: class(),
                    slot: slot(),
                    value: "x".to_string(),
                    pattern: "^y$".to_string(),
                    of_type: None,
                },
                "conformance/pattern-mismatch",
            ),
            (
                ViolationKind::BelowMinimum {
                    class: class(),
                    slot: slot(),
                    value: 1.0,
                    minimum: 2.0,
                    of_type: None,
                },
                "conformance/below-minimum",
            ),
            (
                ViolationKind::AboveMaximum {
                    class: class(),
                    slot: slot(),
                    value: 3.0,
                    maximum: 2.0,
                    of_type: None,
                },
                "conformance/above-maximum",
            ),
            (
                ViolationKind::NotNumericUnderBound {
                    class: class(),
                    slot: slot(),
                    value: text("ten"),
                    of_type: None,
                },
                "conformance/not-numeric-under-bound",
            ),
            (
                ViolationKind::OutsideSpecializedSlot {
                    class: class(),
                    slot: slot(),
                    value: InstanceValue::Scalar(text("x")),
                    parent: "label".to_string(),
                },
                "conformance/outside-specialized-slot",
            ),
            (
                ViolationKind::RulePostconditionFailed {
                    class: class(),
                    rule_index: 0,
                    rule_title: None,
                    slot: slot(),
                    failure: SlotConditionFailure::MustBePresent,
                },
                "conformance/rule-postcondition-failed",
            ),
            (
                ViolationKind::RuleAlternativesFailed {
                    class: class(),
                    rule_index: 0,
                    rule_title: None,
                },
                "conformance/rule-alternatives-failed",
            ),
            (
                ViolationKind::DanglingReference(crate::diagnostics::DanglingInstanceRef {
                    referrer: "w1".to_string(),
                    property: "produced_by".to_string(),
                    target: "gone".to_string(),
                }),
                "conformance/dangling-reference",
            ),
            (
                ViolationKind::UndeclaredField(UndeclaredField {
                    record: "w1".to_string(),
                    class: class(),
                    field: "bogus".to_string(),
                    key_kind: None,
                }),
                "conformance/undeclared-field",
            ),
            (
                ViolationKind::NoRootMatched { candidates: vec![] },
                "conformance/no-root-matched",
            ),
            (
                ViolationKind::ExpansionGap(ExpansionGap {
                    record: "w1".to_string(),
                    slot: slot(),
                    base_slot: "base".to_string(),
                    kind: ExpansionGapKind::InlineRecord,
                    supplied_by: None,
                }),
                "conformance/expansion-gap",
            ),
            (
                ViolationKind::DuplicateIdentifier {
                    id: "w1".to_string(),
                },
                "conformance/duplicate-identifier",
            ),
            (
                ViolationKind::UnusableCollectionEntry(UnusableCollectionEntry {
                    record: None,
                    slot: "wines".to_string(),
                    key: None,
                    reason: "is a number".to_string(),
                }),
                "conformance/unusable-collection-entry",
            ),
            (
                ViolationKind::UndeclaredInlining(UndeclaredInlining {
                    record: None,
                    slot: "wines".to_string(),
                    ranges: ranges(),
                    count: 1,
                    multivalued: true,
                    inlined: None,
                }),
                "conformance/undeclared-inlining",
            ),
            (
                ViolationKind::RootIdCollidesWithRecord {
                    id: "w1".to_string(),
                },
                "conformance/root-id-collides-with-record",
            ),
            (
                ViolationKind::DataNotAMapping,
                "conformance/data-not-a-mapping",
            ),
        ];
        assert_eq!(
            kinds
                .iter()
                .map(|(_, expected)| *expected)
                .collect::<std::collections::BTreeSet<_>>(),
            kind::ALL
                .iter()
                .copied()
                .filter(|kind| kind.starts_with("conformance/"))
                .collect(),
            "the violations here report every listed conformance kind, each once"
        );
        for (violation_kind, expected) in kinds {
            let violation = Violation {
                record: "w1".to_string(),
                kind: violation_kind,
            };
            assert_eq!(
                (
                    Finding::kind(&violation),
                    violation.place(),
                    Finding::message(&violation)
                ),
                (expected, Some("w1"), violation.to_string()),
                "`{violation}` reports its kind, the record it is about, and its sentence"
            );
        }

        let reported = |data: &str| {
            validate_instance_data(&schema(), &serde_norway::from_str(data).expect("yaml"))
                .iter()
                .map(|v| (Finding::kind(v), v.place().map(str::to_string)))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            reported("- not a mapping\n"),
            vec![("conformance/data-not-a-mapping", None)],
            "a finding about the dataset itself names no place"
        );
        assert_eq!(
            reported("wines: [7]\n"),
            vec![(
                "conformance/unusable-collection-entry",
                Some("wines".to_string())
            )],
            "a finding about the container's own slot names the slot"
        );
    }

    #[test]
    fn a_count_over_its_bound_is_a_conformance_violation_at_the_held_record() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "name: s\nclasses:\n  Shelf:\n    tree_root: true\n    attributes:\n      id: \
             {identifier: true}\n      capacity: {range: integer, annotations: {bounds_count_of: \
             {value: {counted_slot: items}}}}\n      bins: {range: Bin, multivalued: true, \
             inlined_as_list: true}\n  Bin:\n    attributes:\n      id: {identifier: true}\n      \
             items: {range: string, multivalued: true}\n",
        )
        .expect("parse schema");
        let violations = validate_instance_data(
            &schema,
            &data("id: s1\ncapacity: 1\nbins:\n  - {id: b1, items: [a, b]}\n"),
        );
        let found = records_and_kinds(&violations);
        assert_eq!(found, vec![("b1", kind::COUNT_BOUND_EXCEEDED)]);
    }

    const PARCEL_SCHEMA: &str = "
name: parcels
id: https://example.org/parcels
default_range: string
enums:
  Status:
    permissible_values:
      open:
      sealed:
  Handling:
    permissible_values:
      fragile:
      standard:
classes:
  Depot:
    tree_root: true
    attributes:
      id: {identifier: true}
      notes: {multivalued: true}
      parcels: {range: Parcel, multivalued: true, inlined_as_list: true}
  Parcel:
    attributes:
      id: {identifier: true}
      label: {required: true}
      status: {range: Status}
      handling: {range: Handling}
      weight: {range: integer, minimum_value: 1, maximum_value: 50}
      code: {pattern: '^P-[0-9]+$'}
      tags: {multivalued: true}
      sender: {range: Parcel}
      route: {range: Parcel, multivalued: true}
      packing: {range: Item}
      contents: {range: Item, multivalued: true, inlined_as_list: true}
      bins: {range: Bin, multivalued: true, inlined: true}
      enclosed: {range: Parcel, multivalued: true, inlined: true}
    rules:
      - title: a sealed parcel has a code
        preconditions: {slot_conditions: {status: {equals_string: sealed}}}
        postconditions: {slot_conditions: {code: {required: true}}}
      - preconditions: {slot_conditions: {status: {equals_string: open}}}
        postconditions: {slot_conditions: {weight: {maximum_value: 10}}}
  Item:
    attributes:
      name: {required: true}
  Bin:
    attributes:
      id: {identifier: true}
";

    fn parcel_schema() -> SchemaDefinition {
        let mut schema: SchemaDefinition =
            serde_norway::from_str(PARCEL_SCHEMA).expect("parse parcel schema");
        crate::linkml_resolve::materialize_default_range(&mut schema);
        schema
    }

    fn parcel_violations(record: &str) -> Vec<Violation> {
        validate_record(&parcel_schema(), "Parcel", &data(record)).expect("Parcel is declared")
    }

    fn in_a_dataset(record: &str) -> Vec<Violation> {
        validate_instance_data(
            &parcel_schema(),
            &data(&format!("id: d0\nparcels:\n  - {record}\n")),
        )
    }

    fn kinds(violations: &[Violation]) -> Vec<&'static str> {
        violations.iter().map(Finding::kind).collect()
    }

    fn records_and_kinds(violations: &[Violation]) -> Vec<(&str, &'static str)> {
        violations
            .iter()
            .map(|v| (v.record.as_str(), Finding::kind(v)))
            .collect()
    }

    #[test]
    fn a_record_meeting_its_class_has_no_violations() {
        let v = parcel_violations(
            "{id: p1, label: L, status: sealed, code: P-1, weight: 5, contents: [{name: n}]}",
        );
        assert_eq!(v, vec![]);
    }

    #[test]
    fn a_record_gets_the_violations_verify_reports_for_it_in_a_dataset() {
        let record = "{id: p1, status: open, handling: rough, weight: 60, code: X, contents: [{}]}";
        let violations = parcel_violations(record);
        let found = records_and_kinds(&violations);
        assert_eq!(
            found,
            vec![
                ("p1", kind::PATTERN_MISMATCH),
                ("p1", kind::NOT_A_PERMISSIBLE_VALUE),
                ("p1", kind::REQUIRED_SLOT_ABSENT),
                ("p1", kind::ABOVE_MAXIMUM),
                ("p1", kind::RULE_POSTCONDITION_FAILED),
                ("p1.contents[0]", kind::REQUIRED_SLOT_ABSENT),
            ],
            "the record breaks a rule and each kind of slot constraint"
        );
        assert_eq!(violations, in_a_dataset(record));
    }

    #[test]
    fn a_rule_failure_names_the_rule_by_its_label_and_the_slot() {
        let rule_failures = |record: &str| -> Vec<(Option<String>, String)> {
            parcel_violations(record)
                .iter()
                .filter_map(|v| match &v.kind {
                    ViolationKind::RulePostconditionFailed { slot, .. } => {
                        Some((v.kind.rule_label(), slot.clone()))
                    }
                    _ => None,
                })
                .collect()
        };
        assert_eq!(
            rule_failures("{id: p1, label: L, status: sealed}"),
            vec![(
                Some("a sealed parcel has a code".to_string()),
                "code".to_string()
            )],
            "a titled rule is named by its title"
        );
        assert_eq!(
            rule_failures("{id: p1, label: L, status: open, weight: 20}"),
            vec![(Some("#2".to_string()), "weight".to_string())],
            "an untitled rule is named by its position"
        );
    }

    #[test]
    fn only_a_rule_failure_has_a_rule_label() {
        let v = parcel_violations("{id: p1}");
        assert_eq!(kinds(&v), vec![kind::REQUIRED_SLOT_ABSENT]);
        assert_eq!(v[0].kind.rule_label(), None);
    }

    #[test]
    fn a_record_inlined_in_the_one_checked_is_named_by_its_place() {
        let v = parcel_violations("{id: p1, label: L, contents: [{name: n}, {}]}");
        let found = records_and_kinds(&v);
        assert_eq!(found, vec![("p1.contents[1]", kind::REQUIRED_SLOT_ABSENT)]);
    }

    #[test]
    fn a_record_with_no_identifier_is_named_as_the_record_and_what_it_inlines_beneath_it() {
        let v = parcel_violations("{label: L, contents: [{}]}");
        let found = records_and_kinds(&v);
        assert_eq!(
            found,
            vec![
                ("(record)", kind::REQUIRED_SLOT_ABSENT),
                ("(record).contents[0]", kind::REQUIRED_SLOT_ABSENT),
            ]
        );
    }

    #[test]
    fn a_reference_to_a_record_outside_the_one_checked_is_not_a_violation() {
        let record = "{id: p1, label: L, sender: p9}";
        assert_eq!(
            kinds(&in_a_dataset(record)),
            vec![kind::DANGLING_REFERENCE],
            "in a dataset, `sender: p9` is a reference to a record that is not there"
        );
        assert_eq!(parcel_violations(record), vec![]);
    }

    #[derive(serde::Serialize)]
    struct ParcelDto {
        id: &'static str,
        status: &'static str,
        weight: i64,
        contents: Vec<ItemDto>,
    }

    #[derive(serde::Serialize)]
    struct ItemDto {
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    }

    #[test]
    fn a_json_value_and_a_struct_holding_the_same_record_get_the_same_violations() {
        let schema = parcel_schema();
        let from_json = validate_record(
            &schema,
            "Parcel",
            &serde_json::json!({"id": "p1", "status": "open", "weight": 60, "contents": [{}]}),
        )
        .expect("Parcel is declared");
        let from_struct = validate_record(
            &schema,
            "Parcel",
            &ParcelDto {
                id: "p1",
                status: "open",
                weight: 60,
                contents: vec![ItemDto { name: None }],
            },
        )
        .expect("Parcel is declared");
        assert!(
            !from_json.is_empty(),
            "the record should break the schema; got: {from_json:?}"
        );
        assert_eq!(from_struct, from_json);
    }

    #[test]
    fn a_class_the_schema_does_not_declare_is_an_error_naming_it() {
        match validate_record(&parcel_schema(), "Crate", &data("{}")) {
            Err(RecordError::UnknownClass(class)) => assert_eq!(class, "Crate"),
            other => panic!("expected UnknownClass, got {other:?}"),
        }
    }

    #[test]
    fn a_value_that_is_not_a_mapping_is_an_error() {
        match validate_record(&parcel_schema(), "Parcel", &data("[p1]")) {
            Err(RecordError::NotAMapping { class }) => assert_eq!(class, "Parcel"),
            other => panic!("expected NotAMapping, got {other:?}"),
        }
    }

    const ANCHORED_SCHEMA: &str = "
id: https://example.org/bench
name: bench
default_range: string
classes:
  Bench:
    tree_root: true
    slots: [id, target_schema, questions]
  Question:
    slots: [id, expected_anchors]
  DomainRecord:
    slots: [id]
slots:
  id: {identifier: true}
  target_schema: {range: uri}
  questions: {range: Question, multivalued: true, inlined_as_list: true}
  expected_anchors:
    range: DomainRecord
    multivalued: true
    annotations:
      expand_against: target_schema
";

    fn anchored_schema() -> SchemaDefinition {
        let mut schema: SchemaDefinition =
            serde_norway::from_str(ANCHORED_SCHEMA).expect("parse anchored schema");
        crate::linkml_resolve::materialize_default_range(&mut schema);
        schema
    }

    /// A schema whose `Question` expands its anchors against its own
    /// `target_schema` (and others against its `other_base`), held as
    /// `classes` (YAML, indented under `classes:`) declare.
    fn anchored_with(classes: &str) -> SchemaDefinition {
        let mut schema: SchemaDefinition = serde_norway::from_str(&format!(
            "
id: https://example.org/bench
name: bench
default_range: string
slots:
  id: {{identifier: true}}
  target_schema: {{range: uri}}
  other_base: {{range: uri}}
  questions: {{range: Question, multivalued: true, inlined_as_list: true}}
  cited_questions: {{range: Question, multivalued: true}}
  entries: {{range: Entry, multivalued: true, inlined_as_list: true}}
  sections: {{range: Section, multivalued: true, inlined_as_list: true}}
  expected_anchors:
    range: DomainRecord
    multivalued: true
    annotations: {{expand_against: target_schema}}
  other_anchors:
    range: DomainRecord
    multivalued: true
    annotations: {{expand_against: other_base}}
classes:
  Entry: {{}}
  Question:
    is_a: Entry
    slots: [id, target_schema, expected_anchors, other_base, other_anchors]
  DomainRecord:
    slots: [id]
  Profile:
    attributes:
      name: {{}}
{classes}"
        ))
        .expect("parse anchored schema");
        crate::linkml_resolve::materialize_default_range(&mut schema);
        schema
    }

    #[test]
    fn a_lone_records_absent_base_is_a_gap_unless_a_class_holding_it_states_one() {
        type Found = &'static [(&'static str, &'static str)];
        let gap: Found = &[("q1", kind::EXPANSION_GAP)];
        let cases: [(&str, &str, Found); 8] = [
            (
                "a record inlining it",
                "  Section:\n    slots: [target_schema, questions]\n",
                &[],
            ),
            (
                "a record holding a record inlining it",
                "  Shelf:\n    slots: [target_schema, sections]\n  \
                 Section:\n    slots: [questions]\n",
                &[],
            ),
            (
                "a record inlining its parent class",
                "  Section:\n    slots: [target_schema, entries]\n",
                &[],
            ),
            (
                "only the record's own class",
                "  Section:\n    slots: [questions]\n",
                gap,
            ),
            (
                "only a record referencing it",
                "  Section:\n    slots: [target_schema, cited_questions]\n",
                gap,
            ),
            // In a dataset such a root supplies its base only to a record
            // authored inline at a reference slot, itself a finding.
            (
                "only a root referencing it",
                "  Bench:\n    tree_root: true\n    slots: [id, target_schema, cited_questions]\n",
                gap,
            ),
            (
                "only a record inlining it, as another base",
                "  Section:\n    slots: [other_base, questions]\n",
                gap,
            ),
            (
                "a record inlining it, class-ranged there",
                "  Section:\n    slots: [target_schema, questions]\n    \
                 slot_usage:\n      target_schema: {range: Profile}\n",
                gap,
            ),
        ];
        for (case, classes, expected) in cases {
            let v = validate_record(
                &anchored_with(classes),
                "Question",
                &data("{id: q1, expected_anchors: [cabernet]}"),
            )
            .expect("Question is declared");
            assert_eq!(records_and_kinds(&v), expected, "the base slot on {case}");
        }
    }

    #[test]
    fn an_expansion_gap_that_is_the_records_own_is_still_reported() {
        let v = validate_record(
            &anchored_schema(),
            "Question",
            &data("{id: q1, expected_anchors: [{id: d1}]}"),
        )
        .expect("Question is declared");
        assert_eq!(
            records_and_kinds(&v),
            vec![
                ("q1", kind::EXPANSION_GAP),
                ("q1", kind::UNDECLARED_INLINING)
            ]
        );
    }

    #[derive(serde::Serialize)]
    enum Measure {
        Grams(i64),
    }

    #[derive(serde::Serialize)]
    struct WeighedParcel {
        id: &'static str,
        label: &'static str,
        weight: Measure,
        contents: Vec<Measure>,
    }

    #[test]
    fn a_struct_and_its_json_get_the_same_violations_when_it_holds_an_enum_variant() {
        let parcel = WeighedParcel {
            id: "p1",
            label: "L",
            weight: Measure::Grams(5),
            contents: vec![Measure::Grams(1)],
        };
        assert_eq!(
            validate_record(&parcel_schema(), "Parcel", &parcel).expect("Parcel is declared"),
            in_a_dataset("{id: p1, label: L, weight: {Grams: 5}, contents: [{Grams: 1}]}")
        );
    }

    #[derive(serde::Serialize)]
    struct RawParcel {
        id: &'static str,
        label: &'static str,
        weight: Box<serde_json::value::RawValue>,
        contents: Box<serde_json::value::RawValue>,
    }

    #[test]
    fn a_struct_holding_raw_json_gets_the_violations_of_the_json_it_holds() {
        let raw_json = |text: &str| {
            serde_json::value::RawValue::from_string(text.to_string()).expect("valid JSON")
        };
        let raw = RawParcel {
            id: "p1",
            label: "L",
            weight: raw_json("60"),
            contents: raw_json(r#"[{"name":"\ud83d\ude00"},{},{}]"#),
        };
        assert_eq!(
            validate_record(&parcel_schema(), "Parcel", &raw).expect("Parcel is declared"),
            in_a_dataset("{id: p1, label: L, weight: 60, contents: [{name: x}, {}, {}]}")
        );
    }

    #[test]
    fn a_number_reads_as_the_dataset_reads_its_json_spelling() {
        for (json, yaml) in [
            ("7", "7"),
            ("-3", "-3"),
            ("2.5", "2.5"),
            ("18446744073709551616", "1.8446744073709552e19"),
        ] {
            let body: serde_json::Value = serde_json::from_str(&format!(
                r#"{{"id": "p1", "label": "L", "weight": {json}}}"#
            ))
            .expect("parse JSON");
            assert_eq!(
                validate_record(&parcel_schema(), "Parcel", &body).expect("Parcel is declared"),
                in_a_dataset(&format!("{{id: p1, label: L, weight: {yaml}}}")),
                "weight: {json}"
            );
        }
    }

    #[derive(serde::Serialize)]
    struct FloatParcel {
        id: &'static str,
        weight: f64,
    }

    #[test]
    fn a_float_json_cannot_hold_is_absent() {
        for weight in [f64::INFINITY, f64::NAN] {
            assert_eq!(
                validate_record(
                    &parcel_schema(),
                    "Parcel",
                    &FloatParcel { id: "p1", weight }
                )
                .expect("Parcel is declared"),
                in_a_dataset("{id: p1}"),
                "weight: {weight}"
            );
        }
    }

    const RACK_SCHEMA: &str = "
id: https://example.org/racks
name: racks
default_range: string
classes:
  Rack:
    attributes:
      id: {identifier: true}
      shelves: {range: Shelf, multivalued: true, inlined: true}
      switches: {range: Switch, multivalued: true, inlined: true}
  Shelf:
    attributes:
      level: {key: true, range: integer}
      label: {required: true}
  Switch:
    attributes:
      state: {key: true, range: boolean}
      label: {required: true}
";

    fn rack_schema() -> SchemaDefinition {
        let mut schema: SchemaDefinition =
            serde_norway::from_str(RACK_SCHEMA).expect("parse rack schema");
        crate::linkml_resolve::materialize_default_range(&mut schema);
        schema
    }

    #[derive(serde::Serialize)]
    struct Labeled {
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<&'static str>,
    }

    #[derive(serde::Serialize)]
    struct Rack {
        id: &'static str,
        shelves: std::collections::BTreeMap<i64, Labeled>,
        switches: std::collections::BTreeMap<bool, Labeled>,
    }

    #[test]
    fn a_number_or_boolean_dict_key_reads_as_its_text() {
        let rack = Rack {
            id: "r1",
            shelves: [
                (1, Labeled { label: Some("top") }),
                (2, Labeled { label: None }),
            ]
            .into(),
            switches: [(true, Labeled { label: None })].into(),
        };
        let quoted =
            data("{id: r1, shelves: {'1': {label: top}, '2': {}}, switches: {'true': {}}}");
        let schema = rack_schema();
        assert_eq!(
            validate_record(&schema, "Rack", &rack).expect("Rack is declared"),
            validate_record(&schema, "Rack", &quoted).expect("Rack is declared")
        );
    }

    #[test]
    fn a_map_with_no_json_form_is_an_error() {
        #[derive(serde::Serialize)]
        struct Unkeyed {
            id: &'static str,
            shelves: std::collections::BTreeMap<Option<i64>, Labeled>,
        }
        let record = Unkeyed {
            id: "r1",
            shelves: [(None, Labeled { label: Some("top") })].into(),
        };
        match validate_record(&rack_schema(), "Rack", &record) {
            Err(RecordError::Unserializable(_)) => {}
            other => panic!("expected Unserializable, got {other:?}"),
        }
    }

    // LinkML reads a slot set to null as absent at every range, and refuses
    // a null inside a list at every range (`conformance/probe_null_values.py`).
    #[test]
    fn a_slot_set_to_null_is_absent_whatever_its_range() {
        let record = "{id: p1, label: L, status: null, weight: null, tags: null, \
                      sender: null, route: null, packing: null, contents: null}";
        assert_eq!(in_a_dataset(record), vec![], "in a dataset");
        assert_eq!(parcel_violations(record), vec![], "as one record");
    }

    #[test]
    fn a_required_slot_set_to_null_is_absent() {
        assert_eq!(
            records_and_kinds(&in_a_dataset("{id: p1, label: null}")),
            vec![("p1", kind::REQUIRED_SLOT_ABSENT)]
        );
    }

    #[test]
    fn a_dict_entry_with_a_null_body_is_a_record_with_only_its_key() {
        for (record, found) in [
            ("{id: p1, label: L, bins: {b9: null}}", vec![]),
            (
                "{id: p1, label: L, enclosed: {p9: null}}",
                vec![("p9", kind::REQUIRED_SLOT_ABSENT)],
            ),
        ] {
            assert_eq!(
                records_and_kinds(&in_a_dataset(record)),
                found,
                "{record} in a dataset"
            );
            assert_eq!(
                records_and_kinds(&parcel_violations(record)),
                found,
                "{record} as one record"
            );
        }
        let set = InstanceSet::from_linkml_data(
            &parcel_schema(),
            &data("parcels:\n  - {id: p1, label: L, bins: {b9: null}}\n"),
        );
        let b9 = set.instances.iter().find(|i| i.id == "b9");
        assert_eq!(
            b9.map(|i| i.types.clone()),
            Some(vec!["Bin".to_string()]),
            "the entry builds as a Bin named by its key"
        );
        // A list is no key at all, so that entry carries no id.
        assert_eq!(
            records_and_kinds(&in_a_dataset("{id: p1, label: L, bins: {[a]: null}}")),
            vec![("p1", kind::UNUSABLE_COLLECTION_ENTRY)]
        );
    }

    #[test]
    fn a_dict_key_is_read_by_its_spelling_and_its_identifiers_range() {
        // `conformance/probe_dict_keys.py`: LinkML reads an integer key as
        // the string it spells, as JSON writes every key, and its runtime
        // reads that string as the identifier's range reads it.
        for (key, id) in [("42", "42"), ("-5", "-5"), ("'42'", "42"), ("b1", "b1")] {
            let record = format!("{{id: p1, label: L, bins: {{{key}: {{}}}}}}");
            assert_eq!(
                records_and_kinds(&in_a_dataset(&record)),
                vec![],
                "the key {key} names a bin"
            );
            let set = InstanceSet::from_linkml_data(
                &parcel_schema(),
                &data(&format!("parcels:\n  - {record}\n")),
            );
            assert!(
                set.instances.iter().any(|i| i.id == id),
                "the key {key} names the bin `{id}`; got: {:?}",
                set.instances.iter().map(|i| &i.id).collect::<Vec<_>>()
            );
        }
        for (range, bins, value, want) in [
            ("integer", "{42: {}}", ScalarValue::Integer(42), vec![]),
            (
                "integer",
                "{'042': {id: 42}}",
                ScalarValue::Integer(42),
                vec![],
            ),
            (
                "double",
                "{'1.0': {id: 1.0}}",
                ScalarValue::Float(1.0),
                vec![],
            ),
            ("double", "{'1.5': {}}", ScalarValue::Float(1.5), vec![]),
            (
                "boolean",
                "{'true': {}}",
                ScalarValue::Boolean(true),
                vec![],
            ),
            (
                "integer",
                "{b1: {}}",
                ScalarValue::String("b1".into()),
                vec![("b1", kind::SCALAR_KIND_OUTSIDE_RANGE)],
            ),
        ] {
            let typed: SchemaDefinition = serde_norway::from_str(&PARCEL_SCHEMA.replace(
                "  Bin:\n    attributes:\n      id: {identifier: true}",
                &format!("  Bin:\n    attributes:\n      id: {{identifier: true, range: {range}}}"),
            ))
            .expect("schema");
            let dataset = data(&format!(
                "id: d0\nparcels:\n  - {{id: p1, label: L, bins: {bins}}}\n"
            ));
            let set = InstanceSet::from_linkml_data(&typed, &dataset);
            let bin = set
                .instances
                .iter()
                .find(|i| i.types == ["Bin"])
                .expect("the bin");
            assert_eq!(
                (
                    bin.values_at("id").cloned().collect::<Vec<_>>(),
                    records_and_kinds(&validate_instances(&typed, &set))
                ),
                (vec![InstanceValue::Scalar(value)], want),
                "bins: {bins} with a {range} identifier"
            );
        }
    }

    #[test]
    fn a_dict_key_that_is_no_string_or_integer_names_no_record() {
        // LinkML's runtime spells these as Python does (`True`, `1.5`), so
        // they name no id panschema could agree with it on.
        for (key, says, quotable) in [
            ("true", "the key `true`", true),
            ("1.5", "the key `1.5`", true),
            ("~", "a null as its key", false),
            ("[a]", "a list as its key", false),
        ] {
            let violations = in_a_dataset(&format!("{{id: p1, label: L, bins: {{{key}: null}}}}"));
            let reasons: Vec<&str> = violations
                .iter()
                .filter_map(|v| match &v.kind {
                    ViolationKind::UnusableCollectionEntry(u) => Some(u.reason.as_str()),
                    _ => None,
                })
                .collect();
            assert!(
                violations.len() == 1
                    && matches!(reasons.as_slice(), [reason]
                        if reason.contains(says) && reason.contains("quote it") == quotable),
                "the key {key} names no record, and only a key quoting can fix is told to be \
                 quoted; got: {violations:?}"
            );
        }
    }

    #[test]
    fn two_spellings_of_one_dict_key_are_a_repeated_key() {
        let violations = in_a_dataset("{id: p1, label: L, bins: {42: {}, '42': {}}}");
        assert!(
            matches!(violations.as_slice(), [Violation {
                kind: ViolationKind::UnusableCollectionEntry(u),
                ..
            }] if u.key.as_deref() == Some("42") && u.reason.contains("repeats a key")),
            "`42` and `'42'` spell one key, so the second is reported; got: {violations:?}"
        );
    }

    #[test]
    fn a_dict_entry_whose_body_names_another_record_is_refused() {
        // `conformance/probe_dict_keys.py`: LinkML's runtime refuses a body
        // naming another record than its key does. A key and an id that
        // spell the same record agree, whatever their YAML kinds.
        let refused = |violations: &[Violation]| {
            violations
                .iter()
                .filter_map(|v| match &v.kind {
                    ViolationKind::UnusableCollectionEntry(u) => {
                        Some((u.key.clone(), u.reason.contains("names itself `b2`")))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for (bins, want) in [
            ("{b1: {id: b1}}", vec![]),
            ("{42: {id: 42}}", vec![]),
            ("{b1: {id: b2}}", vec![(Some("b1".to_string()), true)]),
            ("{42: {id: b2}}", vec![(Some("42".to_string()), true)]),
        ] {
            let violations = in_a_dataset(&format!("{{id: p1, label: L, bins: {bins}}}"));
            assert_eq!(
                refused(&violations),
                want,
                "bins: {bins}; got: {violations:?}"
            );
        }
        let numbered: SchemaDefinition = serde_norway::from_str(&PARCEL_SCHEMA.replace(
            "  Bin:\n    attributes:\n      id: {identifier: true}",
            "  Bin:\n    attributes:\n      id: {identifier: true, range: integer}",
        ))
        .expect("schema");
        assert_eq!(
            validate_instance_data(
                &numbered,
                &data("id: d0\nparcels:\n  - {id: p1, label: L, bins: {42: {id: 42}}}\n")
            ),
            vec![],
            "an integer key agrees with the integer id it spells, where LinkML's runtime fails"
        );

        // The refused entry builds nothing and is one entry of its slot.
        let bounded: SchemaDefinition = serde_norway::from_str(&PARCEL_SCHEMA.replace(
            "      bins: {range: Bin, multivalued: true, inlined: true}",
            "      bins: {range: Bin, multivalued: true, inlined: true, maximum_cardinality: 2}",
        ))
        .expect("schema");
        let set = InstanceSet::from_linkml_data(
            &bounded,
            &data("id: d0\nparcels:\n  - {id: p1, label: L, bins: {b1: {id: b2}, b3: {}}}\n"),
        );
        let p1 = set.instances.iter().find(|i| i.id == "p1").expect("p1");
        assert_eq!(
            (
                p1.values_at("bins").count(),
                set.instances
                    .iter()
                    .filter(|i| i.types == ["Bin"])
                    .map(|i| i.id.as_str())
                    .collect::<Vec<_>>(),
                kinds(&validate_instances(&bounded, &set))
            ),
            (2, vec!["b3"], vec![kind::UNUSABLE_COLLECTION_ENTRY]),
            "two entries were written: the refused one builds no record, and the slot is \
             within its maximum of two"
        );

        let any_of: SchemaDefinition = serde_norway::from_str(&PARCEL_SCHEMA.replace(
            "  Bin:\n    attributes:\n      id: {identifier: true}",
            "  Bin:\n    attributes:\n      id: {identifier: true, any_of: [{range: integer}]}",
        ))
        .expect("schema");
        assert_eq!(
            validate_instance_data(
                &any_of,
                &data("id: d0\nparcels:\n  - {id: p1, label: L, bins: {42: {}}}\n")
            ),
            vec![],
            "a key is read by the identifier's effective range, an `any_of` one included"
        );
    }

    // `linkml-validate` accepts this, reading a key set to null as present;
    // the runtime `linkml-convert` loads through drops it and refuses it.
    #[test]
    fn a_slot_a_rule_requires_set_to_null_is_absent() {
        assert_eq!(
            records_and_kinds(&in_a_dataset(
                "{id: p1, label: L, status: sealed, code: null}"
            )),
            vec![("p1", kind::RULE_POSTCONDITION_FAILED)]
        );
    }

    #[test]
    fn an_unusable_entry_is_counted_on_the_record_whose_slot_holds_it() {
        let set = InstanceSet::from_linkml_data(
            &parcel_schema(),
            &data(
                "id: d0\nparcels:\n  - {id: p1, label: L, enclosed: {p9: {label: M, enclosed: {[a]: null}}}}\n",
            ),
        );
        let values = |id: &str| {
            set.instances
                .iter()
                .find(|i| i.id == id)
                .map(|i| i.values_at("enclosed").cloned().collect::<Vec<_>>())
        };
        assert_eq!(
            (values("p1"), values("p9")),
            (
                Some(vec![InstanceValue::Reference {
                    target: "p9".into(),
                    held: true,
                    written: ValueShape::Object,
                }]),
                Some(vec![InstanceValue::Unexpected(ValueShape::UnusableEntry)])
            ),
            "p9's bad entry is p9's, though its slot shares p1's name"
        );
    }

    #[test]
    fn an_entry_reading_as_a_dict_of_records_is_one_unusable_entry_beside_good_ones() {
        const SCHEMA: &str = "name: Estate\ndefault_range: string\nclasses:\n  Root:\n    tree_root: true\n    \
             attributes:\n      id: {identifier: true}\n      buildings: {range: Building, \
             multivalued: true, inlined_as_list: true}\n  Building:\n    attributes:\n      id: \
             {identifier: true}\n      rooms: {range: Room, multivalued: true, inlined_as_list: \
             true}\n  Room:\n    attributes:\n      id: {identifier: true}\n      area: {range: \
             integer}\n";
        let schema: SchemaDefinition = serde_norway::from_str(SCHEMA).expect("schema");
        let yaml = "id: est\nbuildings:\n  - id: b5\n    rooms:\n      - r6: {area: 9}\n        \
                    r7: {area: 12}\n      - {id: r8, area: 1}\n";
        let violations = validate_instance_data(&schema, &data(yaml));
        assert_eq!(
            records_and_kinds(&violations),
            vec![("b5", kind::UNUSABLE_COLLECTION_ENTRY)],
            "the wrapped entry is reported once; got: {violations:?}"
        );
        let set = InstanceSet::from_linkml_data(&schema, &data(yaml));
        let b5 = set.instances.iter().find(|i| i.id == "b5").expect("b5");
        assert!(
            matches!(
                b5.values_at("rooms").collect::<Vec<_>>().as_slice(),
                [
                    InstanceValue::Unexpected(ValueShape::UnusableEntry),
                    InstanceValue::Reference { target, .. },
                ] if target == "r8"
            ),
            "the wrapped entry keeps its shape and the good one beside it stands; got: {:?}",
            b5.values_at("rooms").collect::<Vec<_>>()
        );

        // LinkML counts the wrapped entry as the list's one entry, and
        // reports the list too short as well as the entry
        // (`conformance/probe_value_arity.py`).
        let bounded: SchemaDefinition = serde_norway::from_str(&SCHEMA.replace(
            "rooms: {range: Room, multivalued: true, inlined_as_list: true}",
            "rooms: {range: Room, multivalued: true, inlined_as_list: true, minimum_cardinality: 2}",
        ))
        .expect("schema");
        assert_eq!(
            records_and_kinds(&validate_instance_data(
                &bounded,
                &data(
                    "id: est\nbuildings:\n  - id: b5\n    rooms:\n      - r6: {area: 9}\n        r7: {area: 12}\n"
                )
            )),
            vec![
                ("b5", kind::FEWER_VALUES_THAN_MINIMUM),
                ("b5", kind::UNUSABLE_COLLECTION_ENTRY)
            ],
            "a lone wrapped entry is one entry, below a minimum of two"
        );
    }

    #[test]
    fn a_value_of_the_wrong_list_shape_loads_nothing_and_is_reported() {
        // The cases of `conformance/probe_value_arity.py`, whose
        // single-valued reference `route` is `sender` here and whose
        // multivalued `stops` is `route`: the validator refuses each by its
        // shape, whatever a list's length.
        let shape = (kind::VALUE_SHAPE_OUTSIDE_RANGE, ValueShape::List);
        let not_a_list = (kind::VALUE_NOT_A_LIST, ValueShape::NotAList);
        for (fields, slot, (want, marker)) in [
            ("label: [L]", "label", shape),
            ("label: [L, M]", "label", shape),
            ("label: L, weight: [1]", "weight", shape),
            ("label: L, tags: north", "tags", not_a_list),
            ("label: L, tags: {a: 1}", "tags", not_a_list),
            ("label: L, tags: [[a, b]]", "tags", shape),
            ("label: L, sender: [p2]", "sender", shape),
            ("label: L, route: p2", "route", not_a_list),
            ("label: L, route: [[p2]]", "route", shape),
        ] {
            let record = format!("{{id: p1, {fields}}}");
            for (how, violations) in [
                ("in a dataset", in_a_dataset(&record)),
                ("alone", parcel_violations(&record)),
            ] {
                assert_eq!(
                    records_and_kinds(&violations),
                    vec![("p1", want)],
                    "{fields} {how}; got: {violations:?}"
                );
            }
            let set = InstanceSet::from_linkml_data(
                &parcel_schema(),
                &data(&format!("parcels:\n  - {record}\n")),
            );
            let p1 = set.instances.iter().find(|i| i.id == "p1").expect("p1");
            assert_eq!(
                p1.values_at(slot).collect::<Vec<_>>(),
                vec![&InstanceValue::Unexpected(marker)],
                "{fields} loads no value at `{slot}`, only its shape"
            );
        }
        assert_eq!(
            records_and_kinds(&in_a_dataset("{id: p1, label: L, bogus: [a, [b]]}")),
            vec![("p1", kind::UNDECLARED_FIELD)],
            "an undeclared field's list is not checked against a slot it has none of"
        );
        assert_eq!(
            shapes_outside_range(&in_a_dataset("{id: p1, label: L, tags: !custom [a, b]}")),
            vec![("p1", "tags", "a tagged value")],
            "a tagged list is refused as a tagged value, not as one value where a list belongs"
        );
    }

    fn shapes_outside_range(violations: &[Violation]) -> Vec<(&str, &str, &str)> {
        violations
            .iter()
            .map(|v| match &v.kind {
                ViolationKind::ValueShapeOutsideRange { slot, shape, .. } => {
                    (v.record.as_str(), slot.as_str(), shape.as_str())
                }
                other => panic!("expected only value-shape findings; got {other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_null_inside_a_list_is_a_value_outside_its_range() {
        for (slot, list) in [
            ("tags", "[north, null]"),
            ("route", "[p1, null]"),
            ("contents", "[{name: n}, null]"),
        ] {
            let v = in_a_dataset(&format!("{{id: p1, label: L, {slot}: {list}}}"));
            assert_eq!(
                shapes_outside_range(&v),
                vec![("p1", slot, "a null")],
                "{slot}: {list}"
            );
        }
    }

    #[test]
    fn an_undeclared_field_set_to_null_is_still_undeclared() {
        assert_eq!(
            records_and_kinds(&in_a_dataset("{id: p1, label: L, bogus: null}")),
            vec![("p1", kind::UNDECLARED_FIELD)]
        );
    }

    #[test]
    fn a_value_outside_its_range_at_an_identified_containers_scalar_slot_is_reported() {
        for (notes, shape) in [
            ("[north, null]", "a null"),
            ("[north, {a: 1}]", "an object"),
        ] {
            let v = validate_instance_data(
                &parcel_schema(),
                &data(&format!("id: d1\nnotes: {notes}\n")),
            );
            assert_eq!(
                shapes_outside_range(&v),
                vec![("d1", "notes", shape)],
                "notes: {notes}"
            );
        }
    }

    #[test]
    fn an_object_of_objects_at_a_scalar_slot_is_a_value_outside_its_range() {
        let object = "{en: {text: hi}, fr: {text: salut}}";
        assert_eq!(
            shapes_outside_range(&in_a_dataset(&format!("{{id: p1, label: {object}}}"))),
            vec![("p1", "label", "an object")],
            "on a record"
        );
        assert_eq!(
            records_and_kinds(&validate_instance_data(
                &parcel_schema(),
                &data(&format!("id: d1\nnotes: {object}\n")),
            )),
            vec![("d1", kind::VALUE_NOT_A_LIST)],
            "on the container, where the slot holds a list, it is no list"
        );
    }

    #[test]
    fn a_value_meets_a_slots_facets_inside_its_bounds_and_matching_its_pattern() {
        let schema = SchemaDefinition::new("s");
        let mut slot = SlotDefinition::new("s");
        slot.minimum_value = Some(1.0);
        slot.maximum_value = Some(9.0);
        slot.pattern = Some("^x".to_string());
        let text = |s: &str| ScalarValue::String(s.to_string());
        for (scalar, meets) in [
            (ScalarValue::Integer(1), true),
            (ScalarValue::Float(9.0), true),
            (ScalarValue::Integer(0), false),
            (ScalarValue::Float(9.5), false),
            (text("x1"), true),
            (text("y1"), false),
            (ScalarValue::Boolean(true), true),
        ] {
            assert_eq!(
                ValueFacets::of(&slot, &schema).meets(&scalar),
                meets,
                "{scalar:?}: a bound applies to a number and a pattern to a string"
            );
        }
        slot.pattern = Some("(".to_string());
        assert!(
            !ValueFacets::of(&slot, &schema).meets(&text("x1")),
            "nothing meets a pattern that does not compile"
        );
        assert!(
            ValueFacets::of(&SlotDefinition::new("s"), &schema).meets(&text("any")),
            "a slot with no facets is met by every value"
        );
    }
}
