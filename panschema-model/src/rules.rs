//! Shared human-readable projection of a class `rule`'s conditions.
//!
//! One place builds the "when … then …" sentence from a [`ClassRule`]'s
//! pre/postconditions, so every writer that surfaces rules (the HTML card,
//! the graph hover payload) describes them identically — covering
//! `equals_string` / `equals_number`, `value_presence`, `required`, `range`,
//! `pattern`, value bounds, cardinality, and `any_of` alternatives.

use crate::linkml::{
    ClassRule, EnumDefinition, RuleConditions, SchemaDefinition, SlotCondition, ValuePresence,
};
use crate::linkml_resolve::ResolvedSlot;

/// The slots a rule names, split by side: `trigger` slots appear in its
/// preconditions (what makes the rule fire), `governed` slots in its
/// postconditions (what the rule then constrains). Both are deduplicated and
/// sorted. Used to place graph glyphs on governed slots and to highlight a
/// rule's participants on hover.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuleParticipants {
    pub trigger: Vec<String>,
    pub governed: Vec<String>,
}

impl RuleParticipants {
    /// Every slot the rule names on either side, deduplicated and
    /// sorted — the one definition of "participant slot", shared by
    /// the hover-id builder and the slot-card distribution.
    pub fn all_slots(&self) -> Vec<&str> {
        let mut slots: Vec<&str> = self
            .trigger
            .iter()
            .chain(self.governed.iter())
            .map(String::as_str)
            .collect();
        slots.sort_unstable();
        slots.dedup();
        slots
    }
}

/// The permissible-value map key `value` names — matched by key or by
/// the value's `text`, the same membership `validate` enforces for an enum
/// that is not [open](EnumDefinition::is_open) — so
/// what the never-fires diagnostic condemns and the enum card points
/// at is exactly what conforming data may hold. `None` when the value
/// names nothing.
pub fn permitted_value_key<'e>(enum_def: &'e EnumDefinition, value: &str) -> Option<&'e str> {
    enum_def
        .permissible_values
        .get_key_value(value)
        .map(|(key, _)| key.as_str())
        .or_else(|| {
            // Several rows sharing one `text` is pathological; the first
            // by key order answers.
            enum_def
                .permissible_values
                .iter()
                .find(|(key, pv)| pv.text_or(key) == value)
                .map(|(key, _)| key.as_str())
        })
}

/// How a rule is named to a human: its title, or its 1-based position
/// (`#2`) when untitled — a blank title counting as untitled. Callers
/// supply the noun (`` rule `{label}` ``), so titled and untitled rules
/// read uniformly; the one spelling every diagnostic and message uses,
/// so a reader can match a report against the schema.
pub fn rule_label(rule: &ClassRule, index: usize) -> String {
    rule_label_of(rule.title.as_deref(), index)
}

/// [`rule_label`] for a caller that carries the rule's title and 0-based
/// position apart from the rule itself.
pub fn rule_label_of(title: Option<&str>, index: usize) -> String {
    title
        .filter(|t| !t.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("#{}", index + 1))
}

/// The enumerations a rule participates in through its slots: each
/// participant slot whose class-induced range set touches an
/// enumeration. The induced view is the class's own — a `slot_usage`
/// that narrows an inherited union narrows this too. The rule's
/// conditions constrain that enum's value space, so the enum
/// participates through its values. Deduplicated, in participant-slot
/// order; the one derivation the HTML hover ids and the graph payload
/// share.
pub fn participant_enums(
    participants: &RuleParticipants,
    resolved: &std::collections::BTreeMap<String, ResolvedSlot>,
    schema: &SchemaDefinition,
) -> Vec<String> {
    let mut enums = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for slot in participants.all_slots() {
        let Some(rs) = resolved.get(slot) else {
            continue;
        };
        for range in &rs.induced.ranges {
            if schema.enums.contains_key(range) && seen.insert(range.clone()) {
                enums.push(range.clone());
            }
        }
    }
    enums
}

/// One `equals_string` constant a condition set tests against an
/// enum-ranged slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumConstant {
    pub slot: String,
    pub enum_name: String,
    pub value: String,
    /// The constant sits in an `any_of` alternative — one of several
    /// ways to satisfy its side — rather than being demanded outright.
    /// A postcondition alternative is not "required": satisfying a
    /// sibling suffices.
    pub alternative: bool,
}

/// Every `equals_string` constant a condition set tests against an
/// enum-ranged slot — walking the slot conditions, their value-level
/// `any_of` alternatives, and every branch of the set's own `any_of`.
/// A slot counts when its class-induced range set is exactly one
/// enumeration (so a `slot_usage` narrowing an inherited union counts
/// for that class), and that enum has modeled permissible values — a
/// dynamic enum's value forms are not modeled, so nothing sane can be
/// said about its space. Note the deliberate asymmetry with
/// [`participant_enums`]: participation (the graph ring) is true of
/// any enum a union touches, while a value-level claim — a card
/// pointer, a never-fires finding — needs the certainty a union
/// cannot give. Both the never-fires diagnostic and the enum card's
/// pointers consume this walk, so the two can never disagree about
/// which constants are in scope.
pub fn enum_equals_constants(
    conditions: &RuleConditions,
    resolved: &std::collections::BTreeMap<String, ResolvedSlot>,
    schema: &SchemaDefinition,
) -> Vec<EnumConstant> {
    let mut out: Vec<EnumConstant> = Vec::new();
    collect_enum_constants(conditions, resolved, schema, false, &mut out);
    // The `any_of` recursion revisits repeated constants; duplicates are
    // this walk's artifact, so they end here, not at each caller.
    let mut seen = std::collections::BTreeSet::new();
    out.retain(|c| {
        seen.insert((
            c.slot.clone(),
            c.enum_name.clone(),
            c.value.clone(),
            c.alternative,
        ))
    });
    out
}

fn collect_enum_constants(
    conditions: &RuleConditions,
    resolved: &std::collections::BTreeMap<String, ResolvedSlot>,
    schema: &SchemaDefinition,
    in_alternative: bool,
    out: &mut Vec<EnumConstant>,
) {
    for (slot_name, cond) in &conditions.slot_conditions {
        let Some(rs) = resolved.get(slot_name) else {
            continue;
        };
        let [range] = rs.induced.ranges.as_slice() else {
            continue;
        };
        let Some(enum_def) = schema.enums.get(range) else {
            continue;
        };
        if enum_def.is_open() {
            continue;
        }
        let mut push = |value: &str, alternative: bool| {
            out.push(EnumConstant {
                slot: slot_name.clone(),
                enum_name: range.to_string(),
                value: value.to_string(),
                alternative,
            });
        };
        if let Some(v) = &cond.equals_string {
            push(v, in_alternative);
        }
        for alt in &cond.any_of {
            if let Some(v) = &alt.equals_string {
                push(v, true);
            }
        }
    }
    for branch in &conditions.any_of {
        collect_enum_constants(branch, resolved, schema, true, out);
    }
}

/// Collect the trigger and governed slot names a rule references, walking
/// both the direct `slot_conditions` and every `any_of` branch on each side.
pub fn rule_participants(rule: &ClassRule) -> RuleParticipants {
    RuleParticipants {
        trigger: rule
            .preconditions
            .as_ref()
            .map(condition_slots)
            .unwrap_or_default(),
        governed: rule
            .postconditions
            .as_ref()
            .map(condition_slots)
            .unwrap_or_default(),
    }
}

/// Every slot named in a condition set — its own `slot_conditions` keys plus
/// those of every `any_of` branch, recursively — deduplicated and sorted.
fn condition_slots(conditions: &RuleConditions) -> Vec<String> {
    let mut names: Vec<String> = conditions.slot_conditions.keys().cloned().collect();
    for alt in &conditions.any_of {
        names.extend(condition_slots(alt));
    }
    names.sort();
    names.dedup();
    names
}

/// Render a rule's pre/postconditions as one markdown "when … then …"
/// sentence, e.g. "when `status` has value `actual`, then `region` is required", or
/// "when (`verdict` has value `approved`) or (`verdict` has value `rejected`), then
/// `approved_by` is present". `None` when the rule carries no renderable
/// condition on either side (a title/description-only entry).
pub fn rule_summary(rule: &ClassRule) -> Option<String> {
    let when = rule
        .preconditions
        .as_ref()
        .map(describe_conditions)
        .filter(|s| !s.is_empty());
    let then = rule
        .postconditions
        .as_ref()
        .map(describe_conditions)
        .filter(|s| !s.is_empty());

    match (when, then) {
        (Some(w), Some(t)) => Some(format!("when {}, then {}", w.join(", "), t.join(", "))),
        (Some(w), None) => Some(format!("when {}", w.join(", "))),
        (None, Some(t)) => Some(format!("then {}", t.join(", "))),
        (None, None) => None,
    }
}

/// Describe a whole condition set as markdown clauses: its `slot_conditions`
/// plus any `any_of` alternatives. Each `any_of` branch is parenthesized and
/// the branches are joined with "or", so a precondition that fires when
/// `verdict` is `approved` or `rejected` reads
/// "(`verdict` has value `approved`) or (`verdict` has value `rejected`)". A branch that
/// renders nothing is dropped rather than shown as an empty "()".
fn describe_conditions(conditions: &RuleConditions) -> Vec<String> {
    let mut clauses = describe_slot_conditions(&conditions.slot_conditions);
    let alts: Vec<String> = conditions
        .any_of
        .iter()
        .map(|alt| describe_conditions(alt).join(" and "))
        .filter(|s| !s.is_empty())
        .map(|s| format!("({s})"))
        .collect();
    if !alts.is_empty() {
        clauses.push(alts.join(" or "));
    }
    clauses
}

/// Render each slot's condition as a markdown clause, e.g. "`status` has
/// value `actual`" or "`region` is required". Skips a slot whose condition
/// sets none of the fields panschema renders.
fn describe_slot_conditions(
    slot_conditions: &std::collections::BTreeMap<String, SlotCondition>,
) -> Vec<String> {
    slot_conditions
        .iter()
        .filter_map(|(slot, cond)| describe_slot_condition(slot, cond))
        .collect()
}

/// Wrap `text` in a markdown code span that renders as one intact
/// `<code>` element: the delimiter grows past any backtick run inside
/// (CommonMark's out-fencing rule), and content whose edges CommonMark
/// would eat — a boundary backtick, or the space pair its strip rule
/// removes — takes the one-space padding the renderer strips back out.
/// An empty value becomes `` ` ` `` rather than two bare backticks.
/// One representable limit: a value containing a blank line cannot form
/// a code span at all (a span cannot cross a paragraph break) and will
/// render fragmented; the schema itself still carries it faithfully.
/// Slot names take the same wrapping — an identifier never needs it,
/// but a reader-supplied schema (an OWL local name, say) is not obliged
/// to be one, and uniformity costs nothing.
fn code_span(text: &str) -> String {
    if text.is_empty() {
        return "` `".to_string();
    }
    let longest_run = text
        .split(|c: char| c != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let fence = "`".repeat(longest_run + 1);
    // A newline edge pads like a space edge: the renderer turns line
    // endings into spaces, and the strip rule would then eat them.
    let edges = ['`', ' ', '\n', '\r'];
    let needs_padding =
        !text.chars().all(|c| c == ' ') && (text.starts_with(edges) || text.ends_with(edges));
    let pad = if needs_padding { " " } else { "" };
    format!("{fence}{pad}{text}{pad}{fence}")
}

fn describe_slot_condition(slot: &str, cond: &SlotCondition) -> Option<String> {
    // `any_of` on the slot's value: describe each alternative for the same
    // slot and join with "or", e.g. "`verdict` has value `approved` or `verdict` has value
    // `rejected`". Alternatives that render nothing are dropped.
    if !cond.any_of.is_empty() {
        let alts: Vec<String> = cond
            .any_of
            .iter()
            .filter_map(|alt| describe_slot_condition(slot, alt))
            .collect();
        if !alts.is_empty() {
            return Some(alts.join(" or "));
        }
    }

    let mut clauses = Vec::new();
    // "has value" is the membership reading every projection enforces
    // (`sh:hasValue`): on a multivalued slot at least one value equals,
    // so "=" would overstate the constraint.
    if let Some(v) = &cond.equals_string {
        clauses.push(format!("has value {}", code_span(v)));
    }
    if let Some(v) = cond.equals_number {
        clauses.push(format!("has value {}", code_span(&v.to_string())));
    }
    if let Some(vp) = cond.value_presence {
        clauses.push(
            match vp {
                ValuePresence::Present => "is present",
                ValuePresence::Absent => "is absent",
            }
            .to_string(),
        );
    }
    if cond.required {
        clauses.push("is required".to_string());
    }
    if let Some(r) = &cond.range {
        clauses.push(format!("is a {}", code_span(r)));
    }
    if let Some(p) = &cond.pattern {
        clauses.push(format!("matches {}", code_span(p)));
    }
    if let Some(min) = cond.minimum_value {
        clauses.push(format!(">= {min}"));
    }
    if let Some(max) = cond.maximum_value {
        clauses.push(format!("<= {max}"));
    }
    if let Some(min) = cond.minimum_cardinality {
        clauses.push(format!("has at least {min} value(s)"));
    }
    if let Some(max) = cond.maximum_cardinality {
        clauses.push(format!("has at most {max} value(s)"));
    }
    if clauses.is_empty() {
        return None;
    }
    Some(format!("{} {}", code_span(slot), clauses.join(" and ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_value_names_no_permissible_value_that_states_no_text() {
        let enum_def: EnumDefinition = serde_norway::from_str(
            "{name: Stage, permissible_values: {planned: {}, moving: {text: in-transit}}}",
        )
        .unwrap();
        for (value, key) in [
            ("", None),
            ("planned", Some("planned")),
            ("moving", Some("moving")),
            ("in-transit", Some("moving")),
        ] {
            assert_eq!(permitted_value_key(&enum_def, value), key, "`{value}`");
        }
    }

    #[test]
    fn values_containing_backticks_stay_one_code_span() {
        let summary_for = |cond: SlotCondition| {
            rule_summary(&ClassRule {
                title: None,
                description: None,
                preconditions: Some(conds(&[("s", cond)], Vec::new())),
                postconditions: None,
            })
            .expect("summarizes")
        };
        let equals = |v: &str| SlotCondition {
            equals_string: Some(v.to_string()),
            ..Default::default()
        };
        let pattern = |v: &str| SlotCondition {
            pattern: Some(v.to_string()),
            ..Default::default()
        };

        for (cond, expected, why) in [
            (
                pattern("^`x`$"),
                "when `s` matches ``^`x`$``",
                "a value's own backticks are out-fenced so the span stays intact",
            ),
            (
                pattern("^a``b$"),
                "when `s` matches ```^a``b$```",
                "the delimiter grows past the longest backtick run, not to a fixed width",
            ),
            (
                equals("`quoted`"),
                "when `s` has value `` `quoted` ``",
                "a value starting or ending with a backtick gets the space padding \
                 CommonMark strips back out",
            ),
            (
                equals(" actual "),
                "when `s` has value `  actual  `",
                "a value starting or ending with a space is padded too — CommonMark \
                 strips one space pair, which must eat the padding, not the value",
            ),
            (
                equals(""),
                "when `s` has value ` `",
                "an empty value still forms a code span instead of two bare backticks",
            ),
            (
                equals("\nactual\n"),
                "when `s` has value ` \nactual\n `",
                "a newline edge is padded like a space edge — the renderer turns \
                 it into a space the strip rule would otherwise eat",
            ),
            (
                equals("tail`"),
                "when `s` has value `` tail` ``",
                "a backtick at either end alone triggers the padding — both ends \
                 need not match",
            ),
            (
                SlotCondition {
                    equals_number: Some(3.5),
                    ..Default::default()
                },
                "when `s` has value `3.5`",
                "a numeric constant is a schema value and renders as code like a string one",
            ),
        ] {
            assert_eq!(summary_for(cond), expected, "{why}");
        }
    }

    fn conds(slots: &[(&str, SlotCondition)], any_of: Vec<RuleConditions>) -> RuleConditions {
        RuleConditions {
            slot_conditions: slots
                .iter()
                .map(|(n, c)| (n.to_string(), c.clone()))
                .collect(),
            any_of,
        }
    }

    #[test]
    fn rule_participants_split_trigger_and_governed_including_any_of() {
        // ImageApproval shape: an `any_of` precondition over `verdict`, and
        // `value_presence` postconditions on `approved_by` / `approved_at`.
        // Trigger comes from the any_of branches; governed from the
        // postcondition slots — each deduplicated and sorted.
        let eq = |v: &str| SlotCondition {
            equals_string: Some(v.to_string()),
            ..Default::default()
        };
        let present = SlotCondition {
            value_presence: Some(ValuePresence::Present),
            ..Default::default()
        };
        let rule = ClassRule {
            title: None,
            description: None,
            preconditions: Some(conds(
                &[],
                vec![
                    conds(&[("verdict", eq("approved"))], Vec::new()),
                    conds(&[("verdict", eq("rejected"))], Vec::new()),
                ],
            )),
            postconditions: Some(conds(
                &[("approved_by", present.clone()), ("approved_at", present)],
                Vec::new(),
            )),
        };

        let p = rule_participants(&rule);
        assert_eq!(p.trigger, vec!["verdict"], "trigger from any_of branches");
        assert_eq!(
            p.governed,
            vec!["approved_at", "approved_by"],
            "governed slots, sorted + deduped"
        );
    }

    #[test]
    fn slot_level_any_of_renders_as_alternatives_in_the_trigger() {
        // A real-world `ImageApproval` shape: the `verdict` slot
        // condition is an `any_of` over equals_string values. It must render
        // as a "when" trigger, not vanish (which left "then … is present"
        // with no trigger).
        let branch = |v: &str| SlotCondition {
            equals_string: Some(v.to_string()),
            ..Default::default()
        };
        let verdict = SlotCondition {
            any_of: vec![branch("approved"), branch("rejected")],
            ..Default::default()
        };
        let present = SlotCondition {
            value_presence: Some(ValuePresence::Present),
            ..Default::default()
        };
        let rule = ClassRule {
            title: None,
            description: None,
            preconditions: Some(conds(&[("verdict", verdict)], Vec::new())),
            postconditions: Some(conds(&[("approved_by", present)], Vec::new())),
        };

        // Lock the exact human-readable formatting, not just fragments.
        let s = rule_summary(&rule).expect("a slot-level any_of rule must render a summary");
        assert_eq!(
            s,
            "when `verdict` has value `approved` or `verdict` has value `rejected`, \
             then `approved_by` is present"
        );
    }

    #[test]
    fn rule_participants_are_empty_for_a_conditionless_rule() {
        let rule = ClassRule {
            title: Some("t".into()),
            description: None,
            preconditions: None,
            postconditions: None,
        };
        assert_eq!(rule_participants(&rule), RuleParticipants::default());
    }
}
