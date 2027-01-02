//! The relational mapping: the tables a schema becomes, as a value.
//!
//! Enum types, tables, columns, keys, constraints, and linking tables are
//! decided here once, and the `postgres` writer prints them. Depends only
//! on the schema model and identifier casing, never on a writer.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::linkml::{ClassDefinition, SchemaDefinition, SlotDefinition};

/// Every enum type and table a schema's records are stored in.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Tables {
    /// The enum types the tables' columns use, in name order.
    pub(crate) enums: Vec<EnumType>,
    /// A table per class that has one, in class name order, then the
    /// linking tables between them.
    pub(crate) tables: Vec<Table>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct EnumType {
    pub(crate) name: String,
    pub(crate) values: Vec<String>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Table {
    pub(crate) name: String,
    /// A class's table has its key column first.
    pub(crate) columns: Vec<Column>,
    /// The key's columns: one for a class's table, both sides for a
    /// linking table.
    pub(crate) primary_key: Vec<String>,
    /// In the order the DDL states them.
    pub(crate) constraints: Vec<Constraint>,
    pub(crate) foreign_keys: Vec<ForeignKey>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Column {
    pub(crate) name: String,
    /// The type as SQL spells it, an enum's name quoted.
    pub(crate) sql_type: String,
    pub(crate) not_null: bool,
    /// The SQL expression a row takes when it gives no value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) default: Option<String>,
    /// SQL expressions each value must satisfy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) checks: Vec<String>,
}

impl Column {
    fn new(name: String, sql_type: String, not_null: bool) -> Self {
        Self {
            name,
            sql_type,
            not_null,
            default: None,
            checks: Vec::new(),
        }
    }
}

/// A named constraint over a table's columns.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Constraint {
    pub(crate) name: String,
    #[serde(flatten)]
    pub(crate) rule: ConstraintRule,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConstraintRule {
    Unique {
        columns: Vec<String>,
        /// Whether two rows with no value in a column count as equal there.
        nulls_not_distinct: bool,
    },
    /// A SQL expression every row must satisfy.
    Check(String),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ForeignKey {
    pub(crate) name: String,
    pub(crate) column: String,
    pub(crate) to_table: String,
    pub(crate) to_column: String,
}

/// The tables `schema`'s records are stored in.
pub(crate) fn tables(schema: &SchemaDefinition) -> Tables {
    let holders = roots_holding(schema);
    let skips = compute_skips_with(schema, &holders);
    let ownership = ownership(schema, &skips);

    let enums = referenced_enums(schema, &skips)
        .into_iter()
        .map(|name| EnumType {
            name: crate::casing::snake_case(name),
            values: schema.enums[name]
                .permissible_values
                .keys()
                .cloned()
                .collect(),
        })
        .collect();

    let mut tables = Vec::new();
    let mut linking_tables = Vec::new();
    for (class_name, class) in &schema.classes {
        // A class with no table surfaces through `skipped_classes`, unless
        // it is abstract or a mixin, which is not a gap: a mixin's columns
        // land on each mixing class's table.
        if gets_table(class_name, class, &skips) {
            tables.push(class_table(class_name, class, schema, &holders, &ownership));
            linking_tables.extend(class_linking_tables(class_name, class, schema, &ownership));
        }
    }
    // Linking tables come after every class table, so a reader sees the
    // entities first and the relationships between them second.
    tables.append(&mut linking_tables);
    Tables { enums, tables }
}

/// The linking tables standing for `class`'s multivalued class-range slots,
/// but for its key and the collections that put a column on each part instead.
fn class_linking_tables(
    class_name: &str,
    class: &ClassDefinition,
    schema: &SchemaDefinition,
    ownership: &Ownership,
) -> Vec<Table> {
    let pk_slot = class_primary_key(class, schema).slot;
    crate::linkml_resolve::resolve_effective_slots(class, schema)
        .iter()
        .filter(|(name, slot)| {
            pk_slot.as_ref() != Some(*name)
                && is_multivalued(slot)
                && is_class_range(slot, schema)
                && !ownership.places(class_name, name)
        })
        .map(|(name, slot)| linking_table_for(class_name, name, slot, schema))
        .collect()
}

/// The table holding `class`'s records.
fn class_table(
    class_name: &str,
    class: &ClassDefinition,
    schema: &SchemaDefinition,
    holders: &BTreeMap<String, std::collections::BTreeSet<String>>,
    ownership: &Ownership,
) -> Table {
    let table = crate::casing::snake_case(class_name);
    let effective = crate::linkml_resolve::resolve_effective_slots(class, schema);
    let key = class_primary_key(class, schema);
    let pk_slot = key.slot.as_deref();
    // Every constraint below names its columns through this map, the single
    // source of column naming, shared with `skipped_rules`.
    let slot_columns = slot_column_map(class, schema);

    let mut key_column = Column::new(key.col.clone(), key.sql_type.clone(), true);
    match pk_slot {
        // The key names one of this class's effective slots.
        Some(slot) => key_column.checks = column_checks(&key.col, &effective[slot], schema),
        None => key_column.default = Some("gen_random_uuid()".to_string()),
    }
    let mut columns = vec![key_column];
    let mut foreign_keys = Vec::new();

    let scope = record_scope(class_name, class, schema, holders);
    let scope_column = match &scope {
        Some(RecordScope::Scoped { root, nullable, .. }) => Some(KeyColumn {
            key: KeyReference::of(root, schema),
            nullable: *nullable,
        }),
        _ => None,
    };
    let owner_columns = ownership
        .columns
        .get(class_name)
        .map_or(&[][..], Vec::as_slice);
    for KeyColumn { key, nullable } in scope_column.iter().chain(owner_columns) {
        columns.push(Column::new(
            key.col.clone(),
            key.key.sql_type.clone(),
            !nullable,
        ));
        foreign_keys.push(ForeignKey {
            name: format!("{table}_{}_fkey", key.col),
            column: key.col.clone(),
            to_table: key.table.clone(),
            to_column: key.key.col.clone(),
        });
    }

    for (slot_name, slot) in &effective {
        // A multivalued class range has no column here: it becomes a linking
        // table, or, when the collection owns its records, a holder column
        // on each part.
        if pk_slot == Some(slot_name.as_str())
            || (is_multivalued(slot) && is_class_range(slot, schema))
        {
            continue;
        }
        let col = &slot_columns[slot_name];
        // NOT NULL follows the *effective* lower bound: an explicit
        // `minimum_cardinality >= 1` makes a column required even without
        // the `required` flag, the same reconciliation HTML and SHACL use.
        let not_null = crate::linkml_resolve::effective_cardinality(slot).required;
        let range = slot.range.as_deref();
        if let Some((target_name, target)) = range.and_then(|r| schema.classes.get_key_value(r)) {
            let target_key = class_primary_key(target, schema);
            columns.push(Column::new(col.clone(), target_key.sql_type, not_null));
            foreign_keys.push(ForeignKey {
                name: format!("{table}_{}_fkey", crate::casing::snake_case(slot_name)),
                column: col.clone(),
                to_table: crate::casing::snake_case(target_name),
                to_column: target_key.col,
            });
        } else {
            let element = sql_type_for_slot_range(range, schema);
            // A multivalued scalar becomes an array of its element type.
            let sql_type = match is_multivalued(slot) {
                true => format!("{element}[]"),
                false => element,
            };
            let mut column = Column::new(col.clone(), sql_type, not_null);
            column.checks = column_checks(col, slot, schema);
            columns.push(column);
        }
    }

    let mut constraints = Vec::new();
    constraints.extend(record_key_constraint(&table, scope.as_ref()));
    constraints.extend(one_owner_constraint(&table, owner_columns));
    constraints.extend(unique_key_constraints(&table, class, &slot_columns));
    constraints.extend(rule_constraints(&table, class, schema, &slot_columns));

    Table {
        name: table,
        columns,
        primary_key: vec![key.col],
        constraints,
        foreign_keys,
    }
}

/// A key is unique within its scope: the root that holds the record, or
/// every row when no root names one. Counting absent scopes as equal keeps
/// the rows without one unique among themselves too.
fn record_key_constraint(table: &str, scope: Option<&RecordScope>) -> Option<Constraint> {
    let (columns, nulls_not_distinct) = match scope? {
        RecordScope::Scoped { key_col, col, .. } => (vec![col.clone(), key_col.clone()], true),
        RecordScope::Unscoped { key_col } => (vec![key_col.clone()], false),
        RecordScope::Ambiguous(_) => return None,
    };
    Some(Constraint {
        name: format!("{table}_record_key"),
        rule: ConstraintRule::Unique {
            columns,
            nulls_not_distinct,
        },
    })
}

/// A record has one owner, so of several owner columns at most one is set.
fn one_owner_constraint(table: &str, owner_columns: &[KeyColumn]) -> Option<Constraint> {
    let [_, _, ..] = owner_columns else {
        return None;
    };
    let cols: Vec<String> = owner_columns
        .iter()
        .map(|h| quote_ident(&h.key.col))
        .collect();
    Some(Constraint {
        name: format!("{table}_one_owner"),
        rule: ConstraintRule::Check(format!("num_nonnulls({}) <= 1", cols.join(", "))),
    })
}

/// The constraints `unique_keys` declares. A key that names a slot with no
/// column on this table is dropped entirely rather than naming a column
/// that isn't there, the gap `diagnostics::unresolved_unique_key_slots`
/// warns about on the CLI path.
fn unique_key_constraints(
    table: &str,
    class: &ClassDefinition,
    slot_columns: &BTreeMap<String, String>,
) -> Vec<Constraint> {
    class
        .unique_keys
        .iter()
        .filter_map(|(key_name, key)| {
            let columns = key
                .unique_key_slots
                .iter()
                .map(|s| slot_columns.get(s.as_str()).cloned())
                .collect::<Option<Vec<String>>>()?;
            Some(Constraint {
                name: format!("{table}_{}_key", crate::casing::snake_case(key_name)),
                rule: ConstraintRule::Unique {
                    columns,
                    nulls_not_distinct: false,
                },
            })
        })
        .collect()
}

/// Conditional checks from `rules`: `NOT (pre) OR (post)`, the standard SQL
/// encoding of "when precondition holds, postcondition must too". A rule
/// that can't be expressed over the columns is dropped here, and
/// [`skipped_rules`] reports it.
fn rule_constraints(
    table: &str,
    class: &ClassDefinition,
    schema: &SchemaDefinition,
    slot_columns: &BTreeMap<String, String>,
) -> Vec<Constraint> {
    let array_slots = array_column_slots(class, schema);
    class
        .rules
        .iter()
        .enumerate()
        .filter_map(|(i, rule)| {
            let sql = |side| rule_conditions_to_sql(side, slot_columns, &array_slots);
            let pre = sql(rule.preconditions.as_ref()?)?;
            let post = sql(rule.postconditions.as_ref()?)?;
            Some(Constraint {
                name: format!("{table}_rule{i}_check"),
                rule: ConstraintRule::Check(format!("NOT ({pre}) OR ({post})")),
            })
        })
        .collect()
}

/// Double-quote a Postgres identifier, doubling any embedded `"`. Applied
/// to every identifier interpolated into SQL — table, column,
/// enum type, and constraint names. Quoting is unconditional: it makes
/// reserved words (a class named `Order`) legal, and it confines a
/// hostile or merely unusual name to the identifier position instead of
/// letting it alter the statement. Names are snake_cased (lowercased)
/// first, so quoting doesn't change how well-formed names resolve.
pub(crate) fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Which of a scalar slot's value constraints its column can check.
struct Checkable {
    pattern: bool,
    bounds: bool,
}

/// What the column for scalar `slot` can check. An array column checks
/// neither, since no `CHECK` reaches its elements. Otherwise a regex match
/// needs a `text` column and a numeric bound a numeric one: `integer ~
/// text` and `date >= 1` parse and then fail when the table is created.
/// [`column_checks`] emits by this and [`skipped_constraints`] reports by
/// it, so the DDL and the diagnostic cannot disagree.
fn checkable(slot: &SlotDefinition, schema: &SchemaDefinition) -> Checkable {
    let sql_type = sql_type_for_slot_range(slot.range.as_deref(), schema);
    let single = !is_multivalued(slot);
    Checkable {
        pattern: single && sql_type == "text",
        bounds: single && matches!(sql_type.as_str(), "integer" | "double precision"),
    }
}

/// What a scalar column must satisfy, from the slot's value constraints
/// its column can check ([`checkable`]), one expression per `CHECK`.
///
/// - `pattern` → `col ~ 'regex'` (single quotes doubled so the literal
///   can't break the statement, same escaping the enum values use).
/// - `minimum_value` / `maximum_value` → one expression combining both
///   with `AND` when both are set, or just the one side when only one is.
fn column_checks(col: &str, slot: &SlotDefinition, schema: &SchemaDefinition) -> Vec<String> {
    let col = quote_ident(col);
    let can = checkable(slot, schema);
    let pattern = slot
        .pattern
        .as_ref()
        .filter(|_| can.pattern)
        .map(|p| format!("{col} ~ '{}'", p.replace('\'', "''")));
    let bound = match (slot.minimum_value, slot.maximum_value) {
        _ if !can.bounds => None,
        (Some(min), Some(max)) => Some(format!("{col} >= {min} AND {col} <= {max}")),
        (Some(min), None) => Some(format!("{col} >= {min}")),
        (None, Some(max)) => Some(format!("{col} <= {max}")),
        (None, None) => None,
    };
    pattern.into_iter().chain(bound).collect()
}

/// Whether the slot's range names a class in this schema, as opposed to a
/// scalar or an enum. The distinction decides both the column form (foreign
/// key or linking table, versus a plain or array column) and whether a
/// multivalued slot is in scope at all.
fn is_class_range(slot: &SlotDefinition, schema: &SchemaDefinition) -> bool {
    slot.range
        .as_deref()
        .is_some_and(|r| schema.classes.contains_key(r))
}

/// Whether this slot holds a list: the flag, or a `maximum_cardinality`
/// above one, as every other writer reads it.
fn is_multivalued(slot: &SlotDefinition) -> bool {
    crate::linkml_resolve::effective_cardinality(slot).multivalued
}

/// Every effective slot of `class` mapped to the column name it becomes:
/// an identifier to the primary-key column, a single-valued class-range
/// slot to its `{slot}_{target_pk}` foreign-key column, and any other
/// scalar slot, a key included, to its bare `snake_case` name. The one place column
/// naming is decided, so `tables` (emission) and `skipped_rules`
/// (diagnostic) can't disagree about which columns exist.
fn slot_column_map(class: &ClassDefinition, schema: &SchemaDefinition) -> BTreeMap<String, String> {
    let effective = crate::linkml_resolve::resolve_effective_slots(class, schema);
    let key = class_primary_key(class, schema);
    let pk_slot = key.slot;

    let mut map = BTreeMap::new();
    if let Some(pk) = &pk_slot {
        map.insert(pk.clone(), key.col.clone());
    }
    for (slot_name, slot) in &effective {
        if pk_slot.as_deref() == Some(slot_name.as_str()) {
            continue;
        }
        // A multivalued class range lives in its own linking table, so it
        // has no column on this table at all. Leaving it out is what keeps
        // `unique_keys` and `rules` from naming a column that isn't there.
        if is_multivalued(slot) && is_class_range(slot, schema) {
            continue;
        }
        let col = match slot.range.as_deref().and_then(|r| schema.classes.get(r)) {
            Some(target_def) => format!(
                "{}_{}",
                crate::casing::snake_case(slot_name),
                class_primary_key(target_def, schema).col
            ),
            None => crate::casing::snake_case(slot_name),
        };
        map.insert(slot_name.clone(), col);
    }
    map
}

/// The linking table for the multivalued class-range slot `slot_name` on
/// `class_name`: a many-to-many table standing for that slot.
///
/// Both sides are `NOT NULL` and together form the primary key, so a
/// target cannot be listed twice under the same slot. Every such slot gets
/// one but a collection that owns its records ([`owns_records`]), whose
/// records' table names the owner itself, so a relationship whose
/// ownership is undeclared stays storable either way.
fn linking_table_for(
    class_name: &str,
    slot_name: &str,
    slot: &SlotDefinition,
    schema: &SchemaDefinition,
) -> Table {
    let range = slot.range.as_deref().unwrap_or_default();
    let owner = KeyReference::of(class_name, schema);
    let target_key = class_primary_key(&schema.classes[range], schema);
    let slot_col = crate::casing::snake_case(slot_name);
    // Named for the slot rather than the target class, so two slots
    // onto one class stay two distinct relationships.
    let name = format!("{}_{slot_col}", owner.table);
    let target_col = format!("{slot_col}_{}", target_key.col);
    Table {
        primary_key: vec![owner.col.clone(), target_col.clone()],
        constraints: Vec::new(),
        foreign_keys: vec![
            ForeignKey {
                name: format!("{name}_{}_fkey", owner.col),
                column: owner.col.clone(),
                to_table: owner.table,
                to_column: owner.key.col,
            },
            ForeignKey {
                name: format!("{name}_{target_col}_fkey"),
                column: target_col.clone(),
                to_table: crate::casing::snake_case(range),
                to_column: target_key.col,
            },
        ],
        columns: vec![
            Column::new(owner.col, owner.key.sql_type, true),
            Column::new(target_col, target_key.sql_type, true),
        ],
        name,
    }
}

/// Map a rule's `slot_conditions` to a SQL boolean expression — the `AND`
/// of every condition's predicates — or `None` if the conditions can't be
/// expressed as a column `CHECK`. Unexpressible when: the map is empty; a
/// referenced slot isn't a column of this class (`slot_columns` miss); a
/// condition carries a `range` or cardinality field (no single-column SQL
/// form); a condition puts a pattern or value bound on an array column
/// (no per-element `CHECK` form exists — the same gap `pattern`/bounds
/// facets have there); or a condition has no expressible field at all.
///
/// On an array column an equals condition is membership — `'v' = ANY(col)`
/// — the same at-least-one reading the native validator and the SHACL
/// projection give it, so all three projections enforce one semantics.
/// The field → predicate mapping mirrors the HTML "when … then …"
/// sentence (`rules.rs`'s `describe_slot_condition`).
fn rule_conditions_to_sql(
    conds: &crate::linkml::RuleConditions,
    slot_columns: &BTreeMap<String, String>,
    array_slots: &std::collections::BTreeSet<String>,
) -> Option<String> {
    if conds.slot_conditions.is_empty() {
        return None;
    }
    let mut preds = Vec::new();
    for (slot, cond) in &conds.slot_conditions {
        let col = quote_ident(slot_columns.get(slot.as_str())?);
        let is_array = array_slots.contains(slot.as_str());
        // Fields with no single-column CHECK form make the whole rule
        // unexpressible (the HTML card can still render them).
        if cond.range.is_some()
            || cond.minimum_cardinality.is_some()
            || cond.maximum_cardinality.is_some()
        {
            return None;
        }
        if is_array
            && (cond.pattern.is_some()
                || cond.minimum_value.is_some()
                || cond.maximum_value.is_some())
        {
            return None;
        }
        if let Some(v) = &cond.equals_string {
            let literal = v.replace('\'', "''");
            preds.push(if is_array {
                format!("'{literal}' = ANY({col})")
            } else {
                format!("{col} = '{literal}'")
            });
        }
        if let Some(n) = cond.equals_number {
            preds.push(if is_array {
                format!("{n} = ANY({col})")
            } else {
                format!("{col} = {n}")
            });
        }
        if cond.required {
            preds.push(format!("{col} IS NOT NULL"));
        }
        if let Some(p) = &cond.pattern {
            preds.push(format!("{col} ~ '{}'", p.replace('\'', "''")));
        }
        if let Some(m) = cond.minimum_value {
            preds.push(format!("{col} >= {m}"));
        }
        if let Some(m) = cond.maximum_value {
            preds.push(format!("{col} <= {m}"));
        }
    }
    if preds.is_empty() {
        return None;
    }
    Some(preds.join(" AND "))
}

/// The class's slots that render as array columns — multivalued scalars
/// and enums — where equality means membership and per-element facet
/// forms don't exist.
fn array_column_slots(
    class: &ClassDefinition,
    schema: &SchemaDefinition,
) -> std::collections::BTreeSet<String> {
    crate::linkml_resolve::resolve_effective_slots(class, schema)
        .into_iter()
        .filter(|(_, slot)| is_multivalued(slot) && !is_class_range(slot, schema))
        .map(|(name, _)| name)
        .collect()
}

/// A class that gets no table, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedClass {
    pub class: String,
    pub reason: String,
}

/// Classes [`tables`] skips, with a diagnostic naming why:
///
/// - `is_a`, or an `any_of` slot, which the mapping does not yet support;
/// - a class its key names that more than one root with an identifier
///   holds, so its key has no single scope;
/// - a key-named class with a column or constraint that would take a name
///   its record key uses (`uuid`, the scope column, `<table>_record_key`,
///   the scope column's foreign key);
/// - a class whose table would reference one that is never created,
///   through a class-range slot or its scope column, however many steps
///   away.
///
/// An abstract or mixin class isn't reported here — it's not a gap, it
/// deliberately gets no table.
pub fn skipped_classes(schema: &SchemaDefinition) -> Vec<SkippedClass> {
    compute_skips(schema)
        .into_iter()
        .map(|(class, reason)| SkippedClass { class, reason })
        .collect()
}

/// A slot-level value constraint [`tables`] can't project to a `CHECK`, and
/// why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedConstraint {
    pub class: String,
    pub slot: String,
    pub reason: String,
}

/// Value constraints [`tables`] drops, with a diagnostic naming each.
///
/// A `pattern` or a `minimum_value`/`maximum_value` on a **multivalued**
/// slot constrains each element, and Postgres has no `CHECK` form for that
/// over an array column: `arr ~ 'p'` is not an operator, and the subquery
/// over `unnest` that would express it is not allowed inside a `CHECK`.
/// On a single-valued slot, a `pattern` on a column that is not `text` and
/// a bound on one that is not numeric have no operator either. Emitting
/// one anyway yields a script that parses and then fails when the
/// database runs it, which is the worst of the three options. So the
/// constraint is dropped and named here instead.
pub fn skipped_constraints(schema: &SchemaDefinition) -> Vec<SkippedConstraint> {
    let skips = compute_skips(schema);
    let mut out = Vec::new();
    for (class_name, class) in &schema.classes {
        if !gets_table(class_name, class, &skips) {
            continue;
        }
        let effective = crate::linkml_resolve::resolve_effective_slots(class, schema);
        for (slot_name, slot) in &effective {
            if is_class_range(slot, schema) {
                continue;
            }
            let can = checkable(slot, schema);
            let dropped = [
                (slot.pattern.is_some() && !can.pattern).then_some("pattern"),
                ((slot.minimum_value.is_some() || slot.maximum_value.is_some()) && !can.bounds)
                    .then_some("value bounds"),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
            if dropped.is_empty() {
                continue;
            }
            let dropped = dropped.join(" and ");
            let reason = match is_multivalued(slot) {
                true => format!(
                    "{dropped} on a multivalued slot constrains each element, which has no \
                     Postgres CHECK form over an array column"
                ),
                false => format!(
                    "{dropped} has no Postgres CHECK form on a `{}` column",
                    sql_type_for_slot_range(slot.range.as_deref(), schema)
                ),
            };
            out.push(SkippedConstraint {
                class: class_name.clone(),
                slot: slot_name.clone(),
                reason,
            });
        }
    }
    out
}

/// A `rules` entry [`tables`] can't project to a `CHECK` constraint, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedRule {
    pub class: String,
    /// The rule's title, or `rule #<n>` (its position) when it has none.
    pub rule: String,
    pub reason: String,
}

/// Rules [`tables`] can't emit as a conditional `CHECK`, with a diagnostic
/// naming each. A rule is unexpressible when it has only one of
/// pre/postconditions, or a condition side that can't become a column
/// predicate (empty, a `range`/cardinality field, or a slot the class
/// doesn't have). Shares [`slot_column_map`] and [`rule_conditions_to_sql`]
/// with `tables`, so this reports exactly the rules `tables` drops — no
/// drift between the warning and the emitted DDL. Classes that get no table
/// at all (abstract, mixin, or skipped per [`compute_skips`]) contribute no rule
/// diagnostics — their omission is already covered by [`skipped_classes`].
pub fn skipped_rules(schema: &SchemaDefinition) -> Vec<SkippedRule> {
    let skips = compute_skips(schema);
    let mut out = Vec::new();
    for (class_name, class) in &schema.classes {
        if !gets_table(class_name, class, &skips) || class.rules.is_empty() {
            continue;
        }
        let slot_columns = slot_column_map(class, schema);
        let array_slots = array_column_slots(class, schema);
        for (i, rule) in class.rules.iter().enumerate() {
            if let Some(reason) = rule_skip_reason(rule, &slot_columns, &array_slots) {
                out.push(SkippedRule {
                    class: class_name.clone(),
                    rule: crate::rules::rule_label(rule, i),
                    reason,
                });
            }
        }
    }
    out
}

/// Why [`tables`] would skip `rule`, or `None` if it emits a `CHECK`. Calls
/// the same [`rule_conditions_to_sql`] `tables` uses, so the decision is
/// identical.
fn rule_skip_reason(
    rule: &crate::linkml::ClassRule,
    slot_columns: &BTreeMap<String, String>,
    array_slots: &std::collections::BTreeSet<String>,
) -> Option<String> {
    match (&rule.preconditions, &rule.postconditions) {
        (Some(pre), Some(post)) => {
            if rule_conditions_to_sql(pre, slot_columns, array_slots).is_none() {
                Some(
                    "its preconditions can't be expressed as a Postgres CHECK (empty, a `range`/cardinality condition, a pattern or value bound on an array column, or a slot the class doesn't have)"
                        .to_string(),
                )
            } else if rule_conditions_to_sql(post, slot_columns, array_slots).is_none() {
                Some(
                    "its postconditions can't be expressed as a Postgres CHECK (empty, a `range`/cardinality condition, a pattern or value bound on an array column, or a slot the class doesn't have)"
                        .to_string(),
                )
            } else {
                None
            }
        }
        _ => Some("a Postgres CHECK needs both preconditions and postconditions".to_string()),
    }
}

/// The shared computation behind [`skipped_classes`] and [`tables`]'s own
/// exclusion of out-of-scope classes — one pass so the two can't drift.
fn compute_skips(schema: &SchemaDefinition) -> BTreeMap<String, String> {
    compute_skips_with(schema, &roots_holding(schema))
}

/// [`compute_skips`] over an already computed [`roots_holding`].
fn compute_skips_with(
    schema: &SchemaDefinition,
    holders: &BTreeMap<String, std::collections::BTreeSet<String>>,
) -> BTreeMap<String, String> {
    let mut skips = BTreeMap::new();
    for (name, class) in &schema.classes {
        if class.is_abstract_or_mixin() {
            continue;
        }
        if class.is_a.is_some() {
            skips.insert(
                name.clone(),
                "uses `is_a`, which this writer does not yet support".to_string(),
            );
            continue;
        }
        let effective = crate::linkml_resolve::resolve_effective_slots(class, schema);
        if let Some((slot_name, _)) = effective.iter().find(|(_, s)| !s.any_of.is_empty()) {
            skips.insert(
                name.clone(),
                format!(
                    "has polymorphic `any_of` slot `{slot_name}`, which this writer does not yet support"
                ),
            );
            continue;
        }
        if let Some(reason) = record_scope_conflict(name, class, schema, holders) {
            skips.insert(name.clone(), reason);
        }
    }

    // A class whose table would reference one that is never created —
    // through a class-range slot's foreign key, or its scope column's —
    // is skipped too, rather than emit broken DDL. Repeated until nothing
    // changes, so a chain of dependencies is followed to its end: a root
    // is a hub, and dropping one reaches every class scoped to it and
    // every class referencing those. A pass that skips nothing new ends it,
    // so there are never more passes than classes.
    for _ in 0..schema.classes.len() {
        let cascaded: Vec<(String, String)> = schema
            .classes
            .iter()
            .filter(|(name, class)| gets_table(name, class, &skips))
            .filter_map(|(name, class)| {
                missing_table_dependency(name, class, schema, holders, &skips)
                    .map(|reason| (name.clone(), reason))
            })
            .collect();
        let before = skips.len();
        for (name, reason) in cascaded {
            skips.entry(name).or_insert(reason);
        }
        if skips.len() == before {
            break;
        }
    }

    skips
}

/// Whether the script creates a table for `class`: it is neither declared
/// to hold no records of its own (abstract or mixin) nor skipped per
/// [`compute_skips`].
fn gets_table(name: &str, class: &ClassDefinition, skips: &BTreeMap<String, String>) -> bool {
    !class.is_abstract_or_mixin() && !skips.contains_key(name)
}

/// Whether the script creates a table for the class named `name`.
fn has_table(schema: &SchemaDefinition, skips: &BTreeMap<String, String>, name: &str) -> bool {
    schema
        .classes
        .get(name)
        .is_some_and(|c| gets_table(name, c, skips))
}

/// Why `class`'s table would reference a table that is never created —
/// an abstract, mixin, or skipped class, through a class-range slot or the scope
/// column — or `None` when every table it references exists.
fn missing_table_dependency(
    class_name: &str,
    class: &ClassDefinition,
    schema: &SchemaDefinition,
    holders: &BTreeMap<String, std::collections::BTreeSet<String>>,
    skips: &BTreeMap<String, String>,
) -> Option<String> {
    let has_table = |name: &str| has_table(schema, skips, name);
    // Why a class the schema declares has no table, as the clause that
    // finishes "references class `X`, which ...".
    let why_no_table = |name: &str| match schema.classes.get(name) {
        Some(c) if c.mixin => "is a mixin class with no table of its own",
        Some(c) if c.r#abstract => "is an abstract class with no table of its own",
        _ => "is unsupported or itself skipped",
    };
    let effective = crate::linkml_resolve::resolve_effective_slots(class, schema);
    if let Some((slot_name, range)) = effective.iter().find_map(|(slot_name, slot)| {
        slot.range
            .as_deref()
            .filter(|range| schema.classes.contains_key(*range) && !has_table(range))
            .map(|range| (slot_name, range))
    }) {
        return Some(format!(
            "references class `{range}` (via slot `{slot_name}`), which {}",
            why_no_table(range)
        ));
    }
    match record_scope(class_name, class, schema, holders) {
        Some(RecordScope::Scoped { root, .. }) if !has_table(&root) => Some(format!(
            "its records are scoped to root `{root}`, which {}",
            why_no_table(&root)
        )),
        _ => None,
    }
}

/// How a class's table is keyed: the primary-key column, its SQL type,
/// and the slot whose values fill it (`None` when the key is synthetic).
struct TableKey {
    col: String,
    sql_type: String,
    slot: Option<String>,
}

/// The primary key for a class: its identifier, when the identifier names
/// its records
/// ([`record_id_slot`](crate::linkml_resolve::record_id_slot)); a
/// synthetic `uuid` when a key does, since a key is unique only within
/// its scope and so cannot key the table; and a synthetic `id` when
/// nothing names them.
fn class_primary_key(class: &ClassDefinition, schema: &SchemaDefinition) -> TableKey {
    let effective = crate::linkml_resolve::resolve_effective_slots(class, schema);
    let synthetic = |col: &str| TableKey {
        col: col.to_string(),
        sql_type: "uuid".to_string(),
        slot: None,
    };
    match crate::linkml_resolve::record_id_slot(&effective) {
        Some((name, slot)) if slot.identifier => TableKey {
            col: crate::casing::snake_case(name),
            sql_type: sql_type_for_slot_range(slot.range.as_deref(), schema),
            slot: Some(name.clone()),
        },
        Some(_) => synthetic(KEYED_SURROGATE),
        None => synthetic("id"),
    }
}

/// The synthetic primary-key column of a class its key names. Not `id`,
/// which the key slot itself is usually called.
const KEYED_SURROGATE: &str = "uuid";

/// Where the records of a class its key names are unique.
enum RecordScope {
    /// No identifier-named root holds the class: the key is unique among
    /// all its rows.
    Unscoped { key_col: String },
    /// One identifier-named root holds the class — a root keyed on its
    /// identifier, the one a dataset's records mint beneath: the key is
    /// unique within each of that root's records, named by the scope column `col`. The
    /// column is `nullable` when a root without an identifier also holds
    /// the class, since those records have no scope.
    Scoped {
        key_col: String,
        root: String,
        col: String,
        nullable: bool,
    },
    /// More than one identifier-named root holds the class.
    Ambiguous(Vec<String>),
}

/// The scope of `class`'s records, or `None` when no key names them. The
/// instance model mints a key-named record beneath the identifier of the
/// dataset root holding it, and unscoped under a root without one; this is
/// the same rule over the schema.
fn record_scope(
    class_name: &str,
    class: &ClassDefinition,
    schema: &SchemaDefinition,
    holders: &BTreeMap<String, std::collections::BTreeSet<String>>,
) -> Option<RecordScope> {
    let effective = crate::linkml_resolve::resolve_effective_slots(class, schema);
    let (key_name, _) =
        crate::linkml_resolve::record_id_slot(&effective).filter(|(_, slot)| !slot.identifier)?;
    // The column the key becomes, which a class-range key names after its
    // target's key (`<key>_<target_pk>`).
    let key_col = slot_column_map(class, schema)
        .remove(key_name)
        .unwrap_or_else(|| crate::casing::snake_case(key_name));
    let (scoping, shared): (Vec<&String>, Vec<&String>) = holders
        .get(class_name)
        .into_iter()
        .flatten()
        .partition(|root| {
            class_primary_key(&schema.classes[root.as_str()], schema)
                .slot
                .is_some()
        });
    Some(match scoping.as_slice() {
        [] => RecordScope::Unscoped { key_col },
        [root] => {
            let scope = KeyReference::of(root, schema);
            RecordScope::Scoped {
                key_col,
                root: (*root).clone(),
                col: scope.col,
                nullable: !shared.is_empty(),
            }
        }
        _ => RecordScope::Ambiguous(scoping.into_iter().cloned().collect()),
    })
}

/// Why `class` cannot be projected because of its record scope: held by
/// more than one scoping root, a slot column that takes the name of the
/// synthetic key or the scope column, or a constraint that takes the name
/// of the record key's (`<table>_record_key`, the scope column's
/// `<table>_<scope>_fkey`).
fn record_scope_conflict(
    class_name: &str,
    class: &ClassDefinition,
    schema: &SchemaDefinition,
    holders: &BTreeMap<String, std::collections::BTreeSet<String>>,
) -> Option<String> {
    let taken = match record_scope(class_name, class, schema, holders)? {
        RecordScope::Ambiguous(roots) => {
            return Some(format!(
                "its key is unique within the root holding its records, and more than one root \
                 with an identifier holds them ({}), so the scope is ambiguous",
                backticked(&roots)
            ));
        }
        RecordScope::Scoped { col, .. } => vec![KEYED_SURROGATE.to_string(), col],
        RecordScope::Unscoped { .. } => vec![KEYED_SURROGATE.to_string()],
    };
    let columns = slot_column_map(class, schema);
    let effective = crate::linkml_resolve::resolve_effective_slots(class, schema);
    if let Some((key_name, _)) = crate::linkml_resolve::record_id_slot(&effective)
        && !columns.contains_key(key_name)
    {
        return Some(format!(
            "key slot `{key_name}` is multivalued, so it has no column to be unique"
        ));
    }
    if let Some((slot, col)) = columns.into_iter().find(|(_, col)| taken.contains(col)) {
        return Some(format!(
            "slot `{slot}` becomes column `{col}`, which this writer uses for its record key"
        ));
    }

    let table = crate::casing::snake_case(class_name);
    let record_key = format!("{table}_record_key");
    // The constraint's index shares one namespace with every table.
    if relation_names(schema).contains(&record_key) {
        return Some(format!(
            "a table would be named `{record_key}`, which this writer uses for its record key"
        ));
    }
    if let Some(name) = class
        .unique_keys
        .keys()
        .find(|name| format!("{table}_{}_key", crate::casing::snake_case(name)) == record_key)
    {
        return Some(format!(
            "unique key `{name}` would be named `{record_key}`, which this writer uses for its \
             record key"
        ));
    }
    let scope = taken.get(1)?;
    class_range_slot_named(class, scope, schema).map(|slot_name| {
        format!(
            "slot `{slot_name}`'s foreign key would be named `{table}_{scope}_fkey`, which this \
             writer uses for the scope column's"
        )
    })
}

/// Every class mapped to the `tree_root` classes that hold its records: the
/// ranges of a root's collections (its multivalued class-range slots), and
/// whatever the root or a class it holds contains through an inlined slot,
/// transitively. A reference holds nothing.
fn roots_holding(
    schema: &SchemaDefinition,
) -> BTreeMap<String, std::collections::BTreeSet<String>> {
    let mut holders: BTreeMap<String, std::collections::BTreeSet<String>> = BTreeMap::new();
    for (root_name, root) in schema.classes.iter().filter(|(_, c)| c.tree_root) {
        let mut queue: Vec<String> = crate::linkml_resolve::resolve_effective_slots(root, schema)
            .into_values()
            .filter_map(|slot| {
                let (target, target_def) = schema.classes.get_key_value(slot.range.as_deref()?)?;
                (is_multivalued(&slot) || inlines(&slot, target_def, schema))
                    .then(|| target.clone())
            })
            .collect();
        let mut seen = std::collections::BTreeSet::new();
        while let Some(held) = queue.pop() {
            if !seen.insert(held.clone()) {
                continue;
            }
            holders
                .entry(held.clone())
                .or_default()
                .insert(root_name.clone());
            let held_def = &schema.classes[&held];
            for slot in crate::linkml_resolve::resolve_effective_slots(held_def, schema).values() {
                if let Some((target, target_def)) = slot
                    .range
                    .as_deref()
                    .and_then(|r| schema.classes.get_key_value(r))
                    && inlines(slot, target_def, schema)
                {
                    queue.push(target.clone());
                }
            }
        }
    }
    holders
}

/// Every table name the script could create: one per class that is neither
/// abstract nor a mixin, and one per multivalued class-range slot's linking
/// table. An owning collection is counted too, since whether it keeps its
/// linking table is settled only after the skips this feeds.
fn relation_names(schema: &SchemaDefinition) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    for (name, class) in schema
        .classes
        .iter()
        .filter(|(_, c)| !c.is_abstract_or_mixin())
    {
        let table = crate::casing::snake_case(name);
        for (slot_name, slot) in crate::linkml_resolve::resolve_effective_slots(class, schema) {
            if is_multivalued(&slot) && is_class_range(&slot, schema) {
                names.insert(format!("{table}_{}", crate::casing::snake_case(&slot_name)));
            }
        }
        names.insert(table);
    }
    names
}

/// Whether `slot`, which inlines its records of `target`, is a collection
/// that owns them: multivalued, onto a class whose identifier keys its
/// table. For such a class, inlining means the slot declared `inlined` or
/// `inlined_as_list`. `gen-sqlddl` gives each such record a column naming
/// its owner rather than a linking table
/// (`conformance/probe_identifier_columns.py`).
fn owns_records(
    slot: &SlotDefinition,
    target: &ClassDefinition,
    schema: &SchemaDefinition,
) -> bool {
    is_multivalued(slot) && class_primary_key(target, schema).slot.is_some()
}

/// A column naming a row of another class's table, with its foreign key:
/// a key-named class's scope column, or a part's column naming an owner.
struct KeyColumn {
    key: KeyReference,
    nullable: bool,
}

/// An owning collection that keeps a linking table, because its records'
/// table cannot hold a column naming their owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedCollection {
    pub class: String,
    pub slot: String,
    pub reason: String,
}

/// How the owning collections of the classes that get a table project:
/// each placed one as a column on its part's table naming the owner, the
/// rest as linking tables, with why. Read after the skips are settled, so
/// ownership never removes a table.
#[derive(Default)]
struct Ownership {
    /// Part class → the columns naming its owners, in owner name order.
    columns: BTreeMap<String, Vec<KeyColumn>>,
    /// Owning class → the slots such a column stands for.
    placed: BTreeMap<String, std::collections::BTreeSet<String>>,
    linked: Vec<LinkedCollection>,
}

impl Ownership {
    fn places(&self, class_name: &str, slot_name: &str) -> bool {
        self.placed
            .get(class_name)
            .is_some_and(|slots| slots.contains(slot_name))
    }
}

/// One slot of a class with a table that contains records of another.
struct Container {
    class: String,
    slot: String,
    owns: bool,
}

/// Every class with a table mapped to the slots, on classes with tables,
/// that contain its records by the model's inlining rule, each marked
/// when it is an owning collection ([`owns_records`]).
fn containers(
    schema: &SchemaDefinition,
    skips: &BTreeMap<String, String>,
) -> BTreeMap<String, Vec<Container>> {
    let mut containers: BTreeMap<String, Vec<Container>> = BTreeMap::new();
    for (name, class) in schema
        .classes
        .iter()
        .filter(|(n, _)| has_table(schema, skips, n))
    {
        for (slot_name, slot) in crate::linkml_resolve::resolve_effective_slots(class, schema) {
            let Some((part, target)) = slot
                .range
                .as_deref()
                .and_then(|r| schema.classes.get_key_value(r))
            else {
                continue;
            };
            if inlines(&slot, target, schema) {
                containers.entry(part.clone()).or_default().push(Container {
                    class: name.clone(),
                    owns: owns_records(&slot, target, schema),
                    slot: slot_name,
                });
            }
        }
    }
    containers
}

fn ownership(schema: &SchemaDefinition, skips: &BTreeMap<String, String>) -> Ownership {
    let containers = containers(schema, skips);
    let mut ownership = Ownership::default();
    for (part, holding) in &containers {
        let owners: Vec<&Container> = holding.iter().filter(|c| c.owns).collect();
        if owners.is_empty() {
            continue;
        }
        let mut keys: BTreeMap<&str, KeyReference> = owners
            .iter()
            .map(|o| (o.class.as_str(), KeyReference::of(&o.class, schema)))
            .collect();
        let part_columns = slot_column_map(&schema.classes[part.as_str()], schema);
        let (kept, refused): (Vec<_>, Vec<_>) = owners
            .iter()
            .map(|owner| {
                let reason =
                    holder_column_conflict(part, owner, &owners, &keys, &part_columns, schema);
                (*owner, reason)
            })
            .partition(|(_, reason)| reason.is_none());
        ownership
            .linked
            .extend(refused.into_iter().map(|(owner, reason)| LinkedCollection {
                class: owner.class.clone(),
                slot: owner.slot.clone(),
                reason: reason.unwrap_or_default(),
            }));
        // Held only by this one slot: no other slot, owning or not, can
        // hold the record, and no chain of containing slots leads back.
        let nullable = holding.len() > 1
            || schema.classes[part.as_str()].tree_root
            || contains_itself(part, &containers);
        let columns: Vec<KeyColumn> = kept
            .into_iter()
            .filter_map(|(owner, _)| {
                ownership
                    .placed
                    .entry(owner.class.clone())
                    .or_default()
                    .insert(owner.slot.clone());
                // A kept owner holds the part through one slot, so its key
                // is taken once.
                let key = keys.remove(owner.class.as_str())?;
                Some(KeyColumn { key, nullable })
            })
            .collect();
        if !columns.is_empty() {
            ownership.columns.insert(part.clone(), columns);
        }
    }
    ownership
}

/// Owning collections that keep a linking table, with why: their class
/// owns the records through more than one slot, two owners would name the
/// same column, or the records' table already uses the column's name for
/// a column or a foreign key.
pub fn linked_owning_collections(schema: &SchemaDefinition) -> Vec<LinkedCollection> {
    ownership(schema, &compute_skips(schema)).linked
}

/// Why `part`'s table cannot hold a column naming `owner`'s class, among
/// all of `part`'s `owners`, whose keys are `keys`; `part_columns` are
/// the part's own columns.
fn holder_column_conflict(
    part: &str,
    owner: &Container,
    owners: &[&Container],
    keys: &BTreeMap<&str, KeyReference>,
    part_columns: &BTreeMap<String, String>,
    schema: &SchemaDefinition,
) -> Option<String> {
    let slots: Vec<&str> = owners
        .iter()
        .filter(|o| o.class == owner.class)
        .map(|o| o.slot.as_str())
        .collect();
    if slots.len() > 1 {
        return Some(format!(
            "class `{}` owns `{part}` through more than one slot ({}), and one column naming \
             the owner cannot say which",
            owner.class,
            backticked(&slots)
        ));
    }
    let col = &keys[owner.class.as_str()].col;
    let sharing: Vec<&str> = keys
        .iter()
        .filter(|(_, key)| key.col == *col)
        .map(|(class, _)| *class)
        .collect();
    if sharing.len() > 1 {
        return Some(format!(
            "owners {} of `{part}` would each name the column `{col}`",
            backticked(&sharing)
        ));
    }
    if let Some(slot) = part_columns.iter().find(|(_, c)| *c == col).map(|(s, _)| s) {
        return Some(format!(
            "`{part}`'s slot `{slot}` already becomes column `{col}`"
        ));
    }
    class_range_slot_named(&schema.classes[part], col, schema).map(|slot| {
        format!(
            "`{part}`'s slot `{slot}` already has a foreign key named `{}_{col}_fkey`",
            crate::casing::snake_case(part)
        )
    })
}

/// The single-valued class-range slot of `class` named `col` in snake
/// case, whose foreign key is therefore named `<table>_<col>_fkey`, the
/// name a scope or owner column `col` would give its own.
fn class_range_slot_named(
    class: &ClassDefinition,
    col: &str,
    schema: &SchemaDefinition,
) -> Option<String> {
    crate::linkml_resolve::resolve_effective_slots(class, schema)
        .into_iter()
        .find(|(name, slot)| {
            !is_multivalued(slot)
                && is_class_range(slot, schema)
                && crate::casing::snake_case(name) == col
        })
        .map(|(name, _)| name)
}

/// `names` in backticks, comma-separated, as a diagnostic lists them.
fn backticked<S: AsRef<str>>(names: &[S]) -> String {
    names
        .iter()
        .map(|n| format!("`{}`", n.as_ref()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether a chain of containing slots leads from `part` back to itself.
fn contains_itself(part: &str, containers: &BTreeMap<String, Vec<Container>>) -> bool {
    let mut queue = vec![part];
    let mut seen = std::collections::BTreeSet::new();
    while let Some(held) = queue.pop() {
        if !seen.insert(held) {
            continue;
        }
        for container in containers.get(held).into_iter().flatten() {
            if container.class == part {
                return true;
            }
            queue.push(&container.class);
        }
    }
    false
}

/// A column on one table naming a row of `class`'s: the class's table,
/// its key, and the column `<table>_<key column>`.
struct KeyReference {
    table: String,
    key: TableKey,
    col: String,
}

impl KeyReference {
    fn of(class_name: &str, schema: &SchemaDefinition) -> Self {
        let table = crate::casing::snake_case(class_name);
        let key = class_primary_key(&schema.classes[class_name], schema);
        let col = format!("{table}_{}", key.col);
        Self { table, key, col }
    }
}

/// Whether a class-range slot contains its value rather than referencing
/// it: the model's one inlining rule
/// ([`is_inlined`](crate::linkml_resolve::is_inlined)), read against the
/// target's effective slots.
fn inlines(slot: &SlotDefinition, target: &ClassDefinition, schema: &SchemaDefinition) -> bool {
    let effective = crate::linkml_resolve::resolve_effective_slots(target, schema);
    crate::linkml_resolve::is_inlined(slot, &effective)
}

/// Every enum referenced by an effective slot of a class that gets a
/// table, in name-sorted (deterministic) order — the set of `CREATE TYPE`s
/// to emit before any table that references one.
fn referenced_enums<'a>(
    schema: &'a SchemaDefinition,
    skips: &BTreeMap<String, String>,
) -> Vec<&'a str> {
    let mut names = std::collections::BTreeSet::new();
    for (class_name, class) in &schema.classes {
        if !gets_table(class_name, class, skips) {
            continue;
        }
        let effective = crate::linkml_resolve::resolve_effective_slots(class, schema);
        for slot in effective.values() {
            if let Some(range) = &slot.range
                && let Some((enum_name, _)) = schema.enums.get_key_value(range)
            {
                names.insert(enum_name.as_str());
            }
        }
    }
    names.into_iter().collect()
}

/// The Postgres column type for a slot's range: an enum type name (quoted —
/// it's an identifier the DDL itself declares) if the range resolves to
/// a declared enum, else the scalar type mapping (a builtin type keyword,
/// never quoted).
fn sql_type_for_slot_range(range: Option<&str>, schema: &SchemaDefinition) -> String {
    let range = range.unwrap_or("string");
    if schema.enums.contains_key(range) {
        quote_ident(&crate::casing::snake_case(range))
    } else {
        sql_type_for_range(range, schema).to_string()
    }
}

/// Map a LinkML scalar range to its Postgres column type. Mirrors
/// `rust_writer::type_for_range`'s alias set for the primitive ranges.
///
/// `string`/`str`/`uri`/`uriorcurie`/`curie`/`ncname`/`objectidentifier`/
/// `nodeidentifier` all resolve to `"text"` — the same value the `_`
/// fallback below produces for any other unrecognized name — so they're
/// covered by the fallback rather than listed as their own match arm.
fn sql_type_for_range(range: &str, schema: &SchemaDefinition) -> &'static str {
    // Resolve through the shared primitive table (aliases, a custom
    // `types:` entry's `typeof` chain, a root type's `base`) so this
    // column agrees with the primitive every other projection resolves the
    // same range to; non-primitives fall through to `text`.
    let canonical = match crate::primitives::effective_primitive(schema, range) {
        Some(p) => p,
        None => range,
    };
    match canonical {
        "integer" => "integer",
        "boolean" => "boolean",
        "float" | "double" | "decimal" => "double precision",
        "date" => "date",
        "datetime" => "timestamptz",
        "time" => "time",
        _ => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A custom `types:` entry maps to the column type of its primitive,
    /// reached through its `typeof` chain or a root type's `base`, so the
    /// column agrees with what RDF, SHACL, JSON Schema, and the validator
    /// all resolve the same range to.
    #[test]
    fn a_custom_type_column_takes_its_base_primitive_type() {
        use crate::linkml::TypeDefinition;
        let mut schema = SchemaDefinition::new("s");
        let mut score = TypeDefinition::new("Score");
        score.typeof_ = Some("integer".to_string());
        schema.types.insert("Score".to_string(), score);
        let mut counted = TypeDefinition::new("Counted");
        counted.uri = Some("ex:Counted".to_string());
        counted.base = Some("int".to_string());
        schema.types.insert("Counted".to_string(), counted);
        let mut spelled = TypeDefinition::new("Spelled");
        spelled.uri = Some("xsd:integer".to_string());
        spelled.base = Some("str".to_string());
        schema.types.insert("Spelled".to_string(), spelled);
        let mut opaque = TypeDefinition::new("Opaque");
        opaque.typeof_ = Some("Missing".to_string());
        schema.types.insert("Opaque".to_string(), opaque);

        assert_eq!(sql_type_for_slot_range(Some("Score"), &schema), "integer");
        assert_eq!(sql_type_for_slot_range(Some("Counted"), &schema), "integer");
        assert_eq!(
            sql_type_for_slot_range(Some("Spelled"), &schema),
            "text",
            "the base decides, not an XSD uri naming another primitive"
        );
        assert_eq!(sql_type_for_slot_range(Some("Opaque"), &schema), "text");
    }

    /// The DDL leaves `NOT NULL` unsaid on a primary key, which implies it,
    /// so only the value can be checked for it.
    #[test]
    fn a_key_column_is_not_null() {
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Note".to_string(), ClassDefinition::new("Note"));

        let note = &tables(&schema).tables[0];
        assert_eq!(note.primary_key, ["id"]);
        assert!(note.columns[0].not_null);
    }
}
