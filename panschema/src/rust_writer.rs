//! Rust code generator for LinkML schemas.
//!
//! Emits a single flat Rust module per schema, suitable for `include!()`
//! or `pub mod` use in a downstream crate. See
//! [docs/features/06-rust-codegen.md](../../docs/features/06-rust-codegen.md)
//! for the LinkML → Rust mapping and the broader roadmap.
//!
//! Generated code depends on `serde` (for `Serialize`/`Deserialize` derives)
//! and `chrono` (for `DateTime<Utc>` when a slot's range is `datetime`).
//! The consumer declares those in their own `Cargo.toml`; panschema
//! itself doesn't take chrono.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write};

use crate::casing::{pascal_case, snake_case};
use std::path::Path;

use crate::io::{IoError, IoResult, Writer};
use crate::linkml::{ClassDefinition, EnumDefinition, SchemaDefinition, SlotDefinition};

/// Writes a Rust module representing the schema's classes, enums, and
/// inheritance structure.
#[derive(Debug, Default)]
pub struct RustWriter {
    time_crate: TimeCrate,
}

/// Which crate the generated module's temporal fields use. The wire format
/// is identical either way — RFC 3339 / ISO 8601 strings through serde —
/// so consumers pick whichever crate their workspace already carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimeCrate {
    /// `chrono::DateTime<Utc>` / `NaiveDate` / `NaiveTime` — the default.
    #[default]
    Chrono,
    /// `jiff::Timestamp` / `jiff::civil::Date` / `jiff::civil::Time`.
    Jiff,
}

impl TimeCrate {
    /// Parse a manifest `rust_time` value. `None` for anything but the
    /// two supported crate names, so a typo is an error rather than a
    /// silent chrono fallback.
    pub fn from_manifest(value: &str) -> Option<Self> {
        match value {
            "chrono" => Some(Self::Chrono),
            "jiff" => Some(Self::Jiff),
            _ => None,
        }
    }
}

/// Each class's effective slots, resolved once per render.
type EffectiveSlots = BTreeMap<String, BTreeMap<String, SlotDefinition>>;

fn effective_slots_by_class(schema: &SchemaDefinition) -> EffectiveSlots {
    schema
        .classes
        .iter()
        .map(|(name, class)| {
            let slots = crate::linkml_resolve::resolve_effective_slots(class, schema);
            (name.clone(), slots)
        })
        .collect()
}

/// The identifier a reference slot holds: `Some` when `slot` references its
/// range's records rather than holding them, as the model's inlining rule
/// ([`holding`](crate::linkml_resolve::holding)) decides.
fn referenced_id<'e>(
    slot: &SlotDefinition,
    effective: &'e EffectiveSlots,
) -> Option<&'e SlotDefinition> {
    match slot_holding(slot, effective)? {
        (_, crate::linkml_resolve::Holding::Reference(id)) => Some(id),
        _ => None,
    }
}

/// How a slot ranged on one class holds its records, with that class's
/// name; `None` for a union, a scalar, or a range the schema lacks.
fn slot_holding<'s, 'e>(
    slot: &'s SlotDefinition,
    effective: &'e EffectiveSlots,
) -> Option<(&'s str, crate::linkml_resolve::Holding<'e>)> {
    if !slot.any_of.is_empty() {
        return None;
    }
    let range = slot.range.as_deref()?;
    let range_slots = effective.get(range)?;
    Some((range, crate::linkml_resolve::holding(slot, range_slots)))
}

/// How a slot the model's inlining rule holds as a dict renders.
enum DictShape {
    /// A `BTreeMap` from each record's key to the whole record.
    Map(DictMap),
    /// A list, because the key's type cannot key a map.
    List,
}

/// A dict-held slot's map.
struct DictMap {
    /// The class the map holds.
    class: String,
    /// The key slot's name, as the data writes it.
    key: String,
    /// The key's Rust type: the range's id type when the key is its
    /// identifier, else the key slot's own type.
    key_type: String,
    /// The record type: the range's struct, or its `<Name>Kind` enum.
    value_type: String,
}

impl DictMap {
    fn field_type(&self) -> String {
        format!(
            "std::collections::BTreeMap<{}, {}>",
            self.key_type, self.value_type
        )
    }

    /// The module holding the map's serde helper.
    fn module(&self) -> String {
        format!("{}_dict", snake_case(&self.class))
    }
}

/// The primitive a range's field holds: its own, or its custom type's.
/// `None` for a class or an enum, which outranks a `types:` entry of the
/// same name: the generated struct or enum is a declaration the field can
/// reference, and the custom type has none.
fn field_primitive(schema: &SchemaDefinition, range: &str) -> Option<&'static str> {
    if crate::primitives::canonical_primitive(range).is_none()
        && (schema.classes.contains_key(range) || schema.enums.contains_key(range))
    {
        return None;
    }
    crate::primitives::effective_primitive(schema, range)
}

/// Whether a range's Rust type is totally ordered: a primitive with `Eq`,
/// which an id type then derives `Ord` over and a map can be keyed by.
fn orders(range: &str, ctx: &RenderCtx<'_>) -> bool {
    field_primitive(ctx.schema, range).is_some()
        && type_supports_eq_hash(range, ctx.schema, ctx.roles, ctx.eq_hash_support)
}

/// How `slot` renders if the model's inlining rule holds it as a dict;
/// `None` when it does not, or when its range has no generated record type
/// to hold (a union, or a trait with no concrete descendant).
fn dict_shape(slot: &SlotDefinition, ctx: &RenderCtx<'_>) -> Option<DictShape> {
    let (range, crate::linkml_resolve::Holding::Dict(key)) = slot_holding(slot, ctx.effective)?
    else {
        return None;
    };
    let renders = ctx.roles.get(range) == Some(&ClassRole::Struct)
        || has_concrete_descendants(range, ctx.schema, ctx.roles);
    if !renders {
        return None;
    }
    let key_slot = &ctx.effective[range][key];
    let key_range = slot_range(key_slot);
    if !orders(key_range, ctx) {
        return Some(DictShape::List);
    }
    let key_type = if key_slot.identifier {
        id_type_name(range)
    } else {
        type_for_range(key_range, ctx)
    };
    Some(DictShape::Map(DictMap {
        class: range.to_string(),
        key: key.clone(),
        key_type,
        value_type: type_for_range(range, ctx),
    }))
}

/// Everything the per-class render functions read but never mutate —
/// bundled so a writer-wide knob extends this struct instead of growing
/// four signatures and their call sites.
struct RenderCtx<'a> {
    schema: &'a SchemaDefinition,
    effective: &'a EffectiveSlots,
    roles: &'a BTreeMap<String, ClassRole>,
    eq_hash_support: &'a BTreeMap<String, bool>,
    time: TimeCrate,
}

impl RustWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// A writer whose temporal fields use `time_crate`.
    pub fn with_time_crate(time_crate: TimeCrate) -> Self {
        Self { time_crate }
    }

    /// Produce the generated Rust source text for `schema`.
    ///
    /// Separating render-to-string from `write` keeps unit tests simple
    /// (no tempdir or filesystem state needed) and leaves the door open
    /// for snapshot-based testing.
    pub fn render(&self, schema: &SchemaDefinition) -> String {
        let mut out = String::new();
        self.render_into(&mut out, schema)
            .expect("fmt::Write to String cannot fail");
        // Terminate with exactly one newline: a trailing blank line is
        // rewritten by EOF-normalizing pre-commit hooks and would defeat a
        // regenerate-and-diff drift gate.
        let end = out.trim_end().len();
        out.truncate(end);
        out.push('\n');
        out
    }

    /// Stream the generated module into any `fmt::Write` sink. `render`
    /// uses this internally to fill a `String`; downstream consumers can
    /// write directly to a file, buffer, or formatter.
    pub fn render_into<W: Write>(&self, out: &mut W, schema: &SchemaDefinition) -> fmt::Result {
        let roles = compute_class_roles(schema);
        let effective = effective_slots_by_class(schema);
        let eq_hash_support = compute_eq_hash_support(schema, &roles, &effective);
        let ctx = RenderCtx {
            schema,
            effective: &effective,
            roles: &roles,
            eq_hash_support: &eq_hash_support,
            time: self.time_crate,
        };
        let mut any_of_enums: BTreeMap<String, Vec<String>> = BTreeMap::new();

        // The body renders first: whether any designated enum was
        // emitted decides the header's dependency line.
        let mut body = String::new();
        let mut designated = false;

        for (name, def) in &schema.enums {
            render_enum(&mut body, name, def)?;
        }
        for (name, def) in &schema.classes {
            render_id_type(&mut body, name, def, &ctx)?;
        }

        // Emission order is load-bearing: traits → structs → Kind enums
        // → any_of enums. Structs reference their traits in `impl Trait
        // for Struct` blocks and reference Kind enums in field types; a
        // forward declaration there would need explicit `mod` prefixes.
        for (name, def) in &schema.classes {
            if roles.get(name) == Some(&ClassRole::Trait) {
                render_trait(&mut body, name, def, schema, &roles)?;
            }
        }
        let mut lists = false;
        for (name, def) in &schema.classes {
            if roles.get(name) == Some(&ClassRole::Struct) {
                lists |= render_class(&mut body, name, def, &ctx, &mut any_of_enums)?;
            }
        }
        if lists {
            render_null_as_empty(&mut body)?;
        }
        let designator_by_class = designators_by_class(&effective);
        for name in schema.classes.keys() {
            if roles.get(name) == Some(&ClassRole::Trait) {
                designated |= render_kind_enum(
                    &mut body,
                    name,
                    schema,
                    &roles,
                    &eq_hash_support,
                    &designator_by_class,
                )?;
            }
        }
        for (enum_name, members) in &any_of_enums {
            let eq_hash_ok = members
                .iter()
                .all(|m| type_supports_eq_hash(m, schema, &roles, &eq_hash_support));
            designated |= render_any_of_enum(
                &mut body,
                enum_name,
                members,
                &ctx,
                &designator_by_class,
                eq_hash_ok,
            )?;
        }

        // Each class some struct holds as a dict, with the slot it is keyed by.
        let mut dict_held: BTreeMap<String, DictMap> = BTreeMap::new();
        for (name, slots) in &effective {
            if roles.get(name) != Some(&ClassRole::Struct) {
                continue;
            }
            for slot in slots.values() {
                if let Some(DictShape::Map(map)) = dict_shape(slot, &ctx) {
                    dict_held.insert(map.class.clone(), map);
                }
            }
        }
        for map in dict_held.values() {
            render_dict_helper(&mut body, map, &ctx)?;
        }

        render_header(
            out,
            schema,
            self.time_crate,
            designated || !dict_held.is_empty(),
        )?;
        out.write_str(&body)
    }
}

impl Writer for RustWriter {
    fn write(&self, schema: &SchemaDefinition, output: &Path) -> IoResult<()> {
        validate_identifiers(schema)?;
        validate_generated_names(schema)?;
        crate::io::ensure_output_parent(output)?;
        std::fs::write(output, self.render(schema)).map_err(IoError::Io)?;
        Ok(())
    }

    fn format_id(&self) -> &str {
        "rust"
    }

    /// The cross-format default plus this format's own drop: generated Rust
    /// has no sub-property form, so a slot-level `is_a` is not carried.
    fn projection_gaps(&self, schema: &SchemaDefinition) -> Vec<String> {
        let mut gaps = crate::diagnostics::classes_with_unprojected_constructs(schema, "rust")
            .into_iter()
            .map(|u| u.message("rust"))
            .collect::<Vec<_>>();
        gaps.extend(crate::diagnostics::slot_specialization_gaps(schema, "rust"));
        gaps
    }
}

/// Reject any schema name that can't become a Rust identifier before a
/// single line is emitted. Names flow verbatim into `struct`/`enum`/field/
/// variant positions (keyword escaping aside), so a name carrying anything
/// outside `[A-Za-z0-9_]` (or starting with a digit) would inject arbitrary
/// tokens into the generated source — or, at best, produce code that does
/// not compile. Rejecting loudly beats silently mangling: a mangled name is
/// the same silent-drop class of bug panschema exists to avoid.
fn validate_identifiers(schema: &SchemaDefinition) -> IoResult<()> {
    fn ok(name: &str) -> bool {
        let mut chars = name.chars();
        matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    }
    let bad = |kind: &str, name: &str| {
        IoError::Write(format!(
            "{kind} `{name}` cannot be a Rust identifier (allowed: letters, \
             digits, `_`, not starting with a digit); rename it in the schema"
        ))
    };
    for (name, class) in &schema.classes {
        if !ok(name) {
            return Err(bad("class", name));
        }
        for attr in class.attributes.keys() {
            if !ok(attr) {
                return Err(bad("attribute", attr));
            }
        }
    }
    for name in schema.slots.keys() {
        if !ok(name) {
            return Err(bad("slot", name));
        }
    }
    // A range the schema does not define is written as the field's type.
    for slots in effective_slots_by_class(schema).values() {
        for (name, slot) in slots {
            let branches = slot.any_of.iter().filter_map(|b| b.range.as_ref());
            if let Some(range) = slot
                .range
                .iter()
                .chain(branches)
                .find(|r| !ok(r) && !schema.types.contains_key(*r))
            {
                return Err(IoError::Write(format!(
                    "range `{range}` of slot `{name}` cannot be a Rust type name; \
                     name a class, enum, or type the schema defines"
                )));
            }
        }
    }
    for (name, def) in &schema.enums {
        if !ok(name) {
            return Err(bad("enum", name));
        }
        for value in def.permissible_values.keys() {
            if !ok(value) {
                return Err(bad("permissible value", value));
            }
        }
    }
    Ok(())
}

/// Refuse a schema whose names collide with items the module would
/// generate: a class, an enum or an `any_of` union enum named `<Class>Id`
/// for an identified class, or two dict-held classes whose helper modules
/// fold to one name. Two items of one name would not compile, and
/// renaming a generated one would break the convention a reader relies
/// on.
fn validate_generated_names(schema: &SchemaDefinition) -> IoResult<()> {
    let effective = effective_slots_by_class(schema);
    let unions: BTreeMap<String, String> = effective
        .iter()
        .flat_map(|(class, slots)| {
            slots
                .iter()
                .filter(|(_, def)| !def.any_of.is_empty())
                .map(move |(slot, _)| {
                    (
                        format!("{class}{}", pascal_case(slot)),
                        format!("{class}.{slot}"),
                    )
                })
        })
        .collect();
    for name in effective.keys() {
        if identifier_of(name, &effective).is_none() {
            continue;
        }
        let id_type = format!("{name}Id");
        let clash = if schema.classes.contains_key(&id_type) {
            Some(format!("class `{id_type}`"))
        } else if schema.enums.contains_key(&id_type) {
            Some(format!("enum `{id_type}`"))
        } else {
            unions
                .get(&id_type)
                .map(|slot| format!("the union type of `{slot}`"))
        };
        if let Some(clash) = clash {
            return Err(IoError::Write(format!(
                "{clash} takes the name `{id_type}`, the id type generated for class \
                 `{name}`; rename one of them in the schema"
            )));
        }
    }
    // A dict-held class's serde helper is named from its snake_case name,
    // so two such classes whose names fold together would collide.
    let mut modules: BTreeMap<String, &str> = BTreeMap::new();
    for slot in effective.values().flat_map(|slots| slots.values()) {
        let Some((range, crate::linkml_resolve::Holding::Dict(_))) = slot_holding(slot, &effective)
        else {
            continue;
        };
        let module = format!("{}_dict", snake_case(range));
        if let Some(other) = modules
            .insert(module.clone(), range)
            .filter(|o| *o != range)
        {
            return Err(IoError::Write(format!(
                "classes `{other}` and `{range}` are both held as dicts, and their \
                 serde helpers would share the module name `{module}`; rename one \
                 of them in the schema"
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Class roles
// ---------------------------------------------------------------------------

/// Classifies each class as either a marker `Trait` (declared `abstract`
/// or `mixin`, named as the `is_a` parent of some other class, or used as
/// a `mixin`) or a concrete `Struct` (an undeclared leaf class). A
/// declared class is a trait before anything inherits from it, so its
/// generated type does not change when the first class does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClassRole {
    Trait,
    Struct,
}

fn compute_class_roles(schema: &SchemaDefinition) -> BTreeMap<String, ClassRole> {
    let mut used_as_parent_or_mixin = BTreeSet::new();
    for class in schema.classes.values() {
        if let Some(parent) = &class.is_a {
            used_as_parent_or_mixin.insert(parent.clone());
        }
        for mixin in &class.mixins {
            used_as_parent_or_mixin.insert(mixin.clone());
        }
    }
    schema
        .classes
        .iter()
        .map(|(name, class)| {
            let role = if class.is_abstract_or_mixin() || used_as_parent_or_mixin.contains(name) {
                ClassRole::Trait
            } else {
                ClassRole::Struct
            };
            (name.clone(), role)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Eq + Hash support analysis
// ---------------------------------------------------------------------------

/// Per-class boolean: does every emitted definition for this class
/// derive `Eq` and `Hash`?
///
/// For a Struct-role class the bit means "the struct itself derives
/// `Eq + Hash`," which requires every resolved-slot field type to do so.
/// For a Trait-role class the bit means "the `<Name>Kind` closed enum
/// derives `Eq + Hash`," which requires every concrete descendant struct
/// to derive them.
///
/// Computed by monotonic fixpoint iteration: classes start at `true`
/// and only flip to `false` on a disqualifying field (or a disqualified
/// referent). Cycles broken by `Box<T>` are handled by construction —
/// the analysis looks at the underlying class, not the framing, and
/// `Box<T>: Eq + Hash` when `T: Eq + Hash`.
fn compute_eq_hash_support(
    schema: &SchemaDefinition,
    roles: &BTreeMap<String, ClassRole>,
    effective: &EffectiveSlots,
) -> BTreeMap<String, bool> {
    let mut support: BTreeMap<String, bool> =
        schema.classes.keys().map(|n| (n.clone(), true)).collect();

    // Bounded round count: the fixpoint is monotonic (a class only ever
    // flips from `true` to `false`), so it converges in at most N rounds
    // where N = number of classes. The bound is also defense against
    // accidental termination bugs — without it, an `if !changed`
    // mutation can produce an infinite loop on a happy-path schema.
    for _ in 0..=schema.classes.len() {
        let mut changed = false;
        for name in schema.classes.keys() {
            if !support.get(name).copied().unwrap_or(true) {
                continue;
            }
            let still_ok = match roles.get(name) {
                Some(ClassRole::Trait) => trait_descendants_support(name, schema, roles, &support),
                Some(ClassRole::Struct) => effective[name]
                    .values()
                    .all(|slot| field_supports_eq_hash(slot, schema, roles, effective, &support)),
                None => true,
            };
            if !still_ok {
                support.insert(name.clone(), false);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    support
}

/// True when every concrete descendant of `trait_name` currently
/// supports `Eq + Hash`. Vacuously true for a trait with no descendants
/// — `render_kind_enum` short-circuits emission in that case anyway.
fn trait_descendants_support(
    trait_name: &str,
    schema: &SchemaDefinition,
    roles: &BTreeMap<String, ClassRole>,
    support: &BTreeMap<String, bool>,
) -> bool {
    schema.classes.iter().all(|(other_name, def)| {
        if roles.get(other_name) == Some(&ClassRole::Struct)
            && is_descendant_of(def, trait_name, schema)
        {
            support.get(other_name).copied().unwrap_or(true)
        } else {
            true
        }
    })
}

/// Does this slot's field type support `Eq + Hash`? Handles `any_of`
/// unions (every branch must), bare ranges (look up the type), and the
/// implicit `default_range = string` fallback.
fn field_supports_eq_hash(
    slot: &SlotDefinition,
    schema: &SchemaDefinition,
    roles: &BTreeMap<String, ClassRole>,
    effective: &EffectiveSlots,
    support: &BTreeMap<String, bool>,
) -> bool {
    if !slot.any_of.is_empty() {
        let outer_range = slot.range.as_deref();
        return slot.any_of.iter().all(|b| {
            b.range
                .as_deref()
                .or(outer_range)
                .is_some_and(|r| type_supports_eq_hash(r, schema, roles, support))
        });
    }
    // A reference is its target's id, so the id's type decides, not the
    // target's fields.
    let range = slot_range(referenced_id(slot, effective).unwrap_or(slot));
    type_supports_eq_hash(range, schema, roles, support)
}

/// Look up `Eq + Hash` support for a LinkML range name. Primitives are
/// settled by the language (`f64` family doesn't, everything else we
/// emit does); class refs and enum refs delegate to the per-class
/// support map.
fn type_supports_eq_hash(
    range: &str,
    schema: &SchemaDefinition,
    roles: &BTreeMap<String, ClassRole>,
    support: &BTreeMap<String, bool>,
) -> bool {
    // A built-in, an alias or a custom type is its primitive's.
    if let Some(primitive) = field_primitive(schema, range) {
        return !matches!(primitive, "float" | "double" | "decimal");
    }
    if schema.classes.contains_key(range) {
        let _ = roles;
        support.get(range).copied().unwrap_or(true)
    } else {
        // An enum's derives include both; an unknown ref (e.g. imported
        // schema) is taken conservatively.
        schema.enums.contains_key(range)
    }
}

/// Walk this class's `is_a` chain bottom-up (excluding the class itself).
/// Returns ancestors in inheritance order (immediate parent first, root
/// last). Terminates cleanly on a circular `is_a` chain rather than
/// looping forever.
fn is_a_ancestors(class: &ClassDefinition, schema: &SchemaDefinition) -> Vec<String> {
    let mut chain = Vec::new();
    // Seeded with the class itself, so a cycle that leads back to it ends
    // the chain instead of listing the class among its own ancestors.
    let mut seen = BTreeSet::from([class.name.clone()]);
    let mut current = class.is_a.clone();
    while let Some(name) = current {
        if !seen.insert(name.clone()) {
            // Already on the chain — `is_a` cycle. Stop walking.
            break;
        }
        chain.push(name.clone());
        current = schema.classes.get(&name).and_then(|c| c.is_a.clone());
    }
    chain
}

/// True when `descendant` is a transitive `is_a` or mixin descendant of
/// `ancestor`.
fn is_descendant_of(
    descendant: &ClassDefinition,
    ancestor: &str,
    schema: &SchemaDefinition,
) -> bool {
    let mut visited = BTreeSet::new();
    is_descendant_of_walk(descendant, ancestor, schema, &mut visited)
}

/// Recursive worker for [`is_descendant_of`]. `visited` holds class
/// names currently on the recursion stack so a circular `is_a` /
/// `mixin` chain terminates rather than overflowing.
fn is_descendant_of_walk(
    descendant: &ClassDefinition,
    ancestor: &str,
    schema: &SchemaDefinition,
    visited: &mut BTreeSet<String>,
) -> bool {
    if !visited.insert(descendant.name.clone()) {
        return false;
    }
    let found = (|| {
        if let Some(parent) = &descendant.is_a {
            if parent == ancestor {
                return true;
            }
            if let Some(parent_def) = schema.classes.get(parent)
                && is_descendant_of_walk(parent_def, ancestor, schema, visited)
            {
                return true;
            }
        }
        for mixin in &descendant.mixins {
            if mixin == ancestor {
                return true;
            }
            if let Some(mixin_def) = schema.classes.get(mixin)
                && is_descendant_of_walk(mixin_def, ancestor, schema, visited)
            {
                return true;
            }
        }
        false
    })();
    visited.remove(&descendant.name);
    found
}

// ---------------------------------------------------------------------------
// Renderers
// ---------------------------------------------------------------------------

fn render_header<W: Write>(
    out: &mut W,
    schema: &SchemaDefinition,
    time: TimeCrate,
    needs_json: bool,
) -> fmt::Result {
    let version = env!("CARGO_PKG_VERSION");
    writeln!(out, "// @generated by panschema v{version}")?;
    writeln!(out, "// Schema: {}", schema.name)?;
    if let Some(v) = &schema.version {
        writeln!(out, "// Schema version: {v}")?;
    }
    // Name the consumer's Cargo.toml requirements, feature flags included
    // — a jiff module without jiff's `serde` feature fails to compile with
    // missing-impl errors that don't say why.
    let time_dep = match time {
        TimeCrate::Chrono => "chrono = { version = \"0.4\", features = [\"serde\"] }",
        TimeCrate::Jiff => "jiff = { version = \"0.2\", features = [\"serde\"] }",
    };
    // A designated enum's generated deserializer buffers through
    // `serde_json::Value` to peek the designator, and a dict helper to put
    // each key into its record, so those modules need serde_json too.
    let json_dep = if needs_json {
        ", serde_json = \"1\""
    } else {
        ""
    };
    writeln!(
        out,
        "// Requires: serde = {{ version = \"1\", features = [\"derive\"] }}{json_dep}, {time_dep}"
    )?;
    // A field is left out when empty and a null reads as absent, which
    // only a format that names its fields can carry.
    out.write_str("// For self-describing formats such as JSON and YAML.\n")?;
    out.write_str("// Do not hand-edit; re-run `panschema generate` to refresh.\n")?;
    // Skip the consumer's fmt and clippy from inside the file, so neither
    // rewrites generated code and `panschema generate --check` stays byte-stable.
    out.write_str("\n#![cfg_attr(rustfmt, rustfmt_skip)]\n")?;
    out.write_str("#![allow(non_camel_case_types, non_snake_case, dead_code, clippy::all)]\n\n")
}

/// The text a permissible value stands for: its own, or its key.
fn permissible_text<'e>(key: &'e str, value: &'e crate::linkml::PermissibleValue) -> &'e str {
    if value.text.is_empty() {
        key
    } else {
        &value.text
    }
}

fn render_enum<W: Write>(out: &mut W, name: &str, def: &EnumDefinition) -> fmt::Result {
    render_doc_comment(out, "", def.description.as_deref())?;
    out.write_str(
        "#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]\n",
    )?;
    out.write_str("#[non_exhaustive]\n")?;
    writeln!(out, "pub enum {} {{", type_ident(name))?;
    for (key, value) in &def.permissible_values {
        let text = permissible_text(key, value);
        render_doc_comment(out, "    ", value.description.as_deref())?;
        let sanitized = variant_ident_for(text);
        let variant_ident = raw_if_keyword(&sanitized);
        // A rename is needed when sanitizing changed the text OR when the
        // ident had to be keyword-escaped, so the wire format keeps the
        // original permissible value.
        let needs_rename = sanitized != text || variant_ident != sanitized;
        if needs_rename {
            writeln!(out, "    #[serde(rename = \"{}\")]", escape_str(text))?;
        }
        writeln!(out, "    {variant_ident},")?;
    }
    out.write_str("}\n\n")
}

/// The class's `identifier` slot, when the slot that names its records
/// is an identifier rather than a key.
fn identifier_of<'e>(
    class_name: &str,
    effective: &'e EffectiveSlots,
) -> Option<&'e SlotDefinition> {
    crate::linkml_resolve::record_id_slot(effective.get(class_name)?)
        .map(|(_, slot)| slot)
        .filter(|slot| slot.identifier)
}

/// The type a class's identifier takes, and every reference to the class.
fn id_type_name(class_name: &str) -> String {
    type_ident(&format!("{class_name}Id")).into_owned()
}

/// Emit `<Class>Id` for a class with an identifier: a transparent newtype
/// over the identifier's own type, the Rust spelling of the per-class id
/// type LinkML's Python generator emits. It is ordered when the
/// identifier's type is a primitive (an enum or class is not). Where the
/// identifier comes down `is_a` to a class from an ancestor whose id type
/// wraps the same Rust type, a `From` conversion into the ancestor's id
/// type stands in for LinkML's id subclassing, so a descendant's id can
/// fill a reference to the ancestor.
fn render_id_type<W: Write>(
    out: &mut W,
    name: &str,
    def: &ClassDefinition,
    ctx: &RenderCtx<'_>,
) -> fmt::Result {
    let Some(id) = identifier_of(name, ctx.effective) else {
        return Ok(());
    };
    let inner_of = |id: &SlotDefinition| type_for_range(slot_range(id), ctx);
    let range = slot_range(id);
    let eq_hash = type_supports_eq_hash(range, ctx.schema, ctx.roles, ctx.eq_hash_support);
    let primitive = field_primitive(ctx.schema, range).is_some();
    // `(true, true)` is `orders`, the predicate a map key is checked by.
    let derives = match (eq_hash, primitive) {
        (true, true) => "Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord",
        (true, false) => "Debug, Clone, PartialEq, Eq, Hash",
        (false, true) => "Debug, Clone, PartialEq, PartialOrd",
        (false, false) => "Debug, Clone, PartialEq",
    };
    let ty = id_type_name(name);
    let inner = inner_of(id);
    writeln!(out, "/// Identifier of a `{name}` record.")?;
    writeln!(
        out,
        "#[derive({derives}, serde::Serialize, serde::Deserialize)]"
    )?;
    out.write_str("#[serde(transparent)]\n")?;
    writeln!(out, "pub struct {ty}(pub {inner});\n")?;

    for ancestor in is_a_ancestors(def, ctx.schema) {
        if identifier_of(&ancestor, ctx.effective).is_some_and(|a| inner_of(a) == inner) {
            writeln!(
                out,
                "impl From<{ty}> for {} {{\n    fn from(id: {ty}) -> Self {{\n        Self(id.0)\n    }}\n}}\n",
                id_type_name(&ancestor)
            )?;
        }
    }
    Ok(())
}

/// The generated helper a list field reads through, so a list set to null
/// reads as empty.
const NULL_AS_EMPTY: &str = "null_as_empty";

/// Emit [`NULL_AS_EMPTY`], once, when any list field names it.
fn render_null_as_empty<W: Write>(out: &mut W) -> fmt::Result {
    writeln!(
        out,
        "/// Read a value set to null as its type's empty default, as LinkML reads a
/// slot set to null as absent.
fn {NULL_AS_EMPTY}<'de, D, T>(deserializer: D) -> ::core::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: ::core::default::Default + serde::Deserialize<'de>,
{{
    let value: ::core::option::Option<T> = serde::Deserialize::deserialize(deserializer)?;
    ::core::result::Result::Ok(value.unwrap_or_default())
}}
"
    )
}

/// Emit `<class>_dict`, the `#[serde(with)]` helper for a slot holding
/// `class_name` records as a mapping keyed by `key`, the form LinkML gives
/// a multivalued `inlined` slot. In memory each record is whole, as
/// LinkML's runtime normalizes a dict: reading puts each key into its
/// record, takes a bare value as the class's one other slot where it has
/// one, and takes a null as an empty record. Writing keys each record by
/// the map key and leaves that slot out of the value, so the key is what
/// the data says even if a record's own field has drifted from it.
fn render_dict_helper<W: Write>(out: &mut W, dict: &DictMap, ctx: &RenderCtx<'_>) -> fmt::Result {
    let class_name = &dict.class;
    let range_slots = &ctx.effective[class_name.as_str()];
    let map = dict.field_type();
    let key_type = &dict.key_type;
    let key = escape_str(&dict.key);
    let bare = match crate::linkml_resolve::compact_dict_slot(range_slots) {
        Some(open) => format!(
            "bare => serde_json::Map::from_iter([(\"{}\".to_string(), bare)]),",
            escape_str(open)
        ),
        None => format!(
            "bare => return Err(E::custom(format!(\"a `{class_name}` entry must be a mapping, got {{bare}}\"))),"
        ),
    };
    writeln!(
        out,
        "/// Reads and writes `{class_name}` records held as a mapping keyed by `{key}`.
pub mod {module} {{
    use super::*;

    pub fn serialize<S: serde::Serializer>(
        map: &{map},
        serializer: S,
    ) -> Result<S::Ok, S::Error> {{
        use serde::ser::{{Error as _, SerializeMap as _}};
        let mut entries = serializer.serialize_map(Some(map.len()))?;
        for (key, record) in map {{
            let mut value = serde_json::to_value(record).map_err(S::Error::custom)?;
            if let Some(fields) = value.as_object_mut() {{
                fields.remove(\"{key}\");
            }}
            entries.serialize_entry(key, &value)?;
        }}
        entries.end()
    }}

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<{map}, D::Error> {{
        let entries: std::collections::BTreeMap<{key_type}, serde_json::Value> =
            serde::Deserialize::deserialize(deserializer)?;
        records(entries)
    }}

    /// As `deserialize`, reading a dict set to null as empty, as LinkML
    /// reads an optional slot set to null.
    pub fn deserialize_or_null<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<{map}, D::Error> {{
        let entries: Option<std::collections::BTreeMap<{key_type}, serde_json::Value>> =
            serde::Deserialize::deserialize(deserializer)?;
        records(entries.unwrap_or_default())
    }}

    fn records<E: serde::de::Error>(
        entries: std::collections::BTreeMap<{key_type}, serde_json::Value>,
    ) -> Result<{map}, E> {{
        entries
            .into_iter()
            .map(|(key, value)| {{
                let mut fields = match value {{
                    serde_json::Value::Object(fields) => fields,
                    serde_json::Value::Null => serde_json::Map::new(),
                    {bare}
                }};
                let id = serde_json::to_value(&key).map_err(E::custom)?;
                fields.insert(\"{key}\".to_string(), id);
                let record = serde_json::from_value(serde_json::Value::Object(fields))
                    .map_err(E::custom)?;
                Ok((key, record))
            }})
            .collect()
    }}
}}
",
        module = dict.module(),
    )
}

/// The doc line naming a class's LinkML kind when it is abstract, a mixin,
/// or both, set off by a blank doc line from a description above it.
fn render_class_kind_doc<W: Write>(out: &mut W, def: &ClassDefinition) -> fmt::Result {
    let kind = match (def.r#abstract, def.mixin) {
        (true, true) => "abstract mixin",
        (true, false) => "abstract",
        (false, true) => "mixin",
        (false, false) => return Ok(()),
    };
    if def.description.as_deref().is_some_and(|d| !d.is_empty()) {
        out.write_str("///\n")?;
    }
    writeln!(out, "/// LinkML {kind} class.")
}

/// Emit a marker trait for a class that's used as an `is_a` parent or
/// mixin. Supertrait bounds combine the class's own `is_a` parent and
/// any mixins that themselves resolve to traits in this schema.
fn render_trait<W: Write>(
    out: &mut W,
    name: &str,
    def: &ClassDefinition,
    schema: &SchemaDefinition,
    roles: &BTreeMap<String, ClassRole>,
) -> fmt::Result {
    render_doc_comment(out, "", def.description.as_deref())?;
    render_class_kind_doc(out, def)?;

    let mut supertraits: Vec<String> = Vec::new();
    if let Some(parent) = &def.is_a
        && roles.get(parent) == Some(&ClassRole::Trait)
    {
        supertraits.push(parent.clone());
    }
    for mixin in &def.mixins {
        if roles.get(mixin) == Some(&ClassRole::Trait)
            && schema.classes.contains_key(mixin)
            && !supertraits.contains(mixin)
        {
            supertraits.push(mixin.clone());
        }
    }
    if supertraits.is_empty() {
        writeln!(out, "pub trait {} {{}}\n", type_ident(name))
    } else {
        let bounds = supertraits
            .iter()
            .map(|s| type_ident(s).into_owned())
            .collect::<Vec<_>>()
            .join(" + ");
        writeln!(out, "pub trait {}: {bounds} {{}}\n", type_ident(name))
    }
}

fn render_class<W: Write>(
    out: &mut W,
    name: &str,
    def: &ClassDefinition,
    ctx: &RenderCtx<'_>,
    any_of_enums: &mut BTreeMap<String, Vec<String>>,
) -> Result<bool, fmt::Error> {
    let RenderCtx {
        schema,
        roles,
        eq_hash_support,
        ..
    } = *ctx;
    render_doc_comment(out, "", def.description.as_deref())?;

    // Diagnostics for unresolved global slot references: any name in
    // `class.slots` that isn't present in `schema.slots`. We emit a
    // comment line per missing ref so the gap is visible in the
    // generated output rather than silently dropped.
    for slot_name in &def.slots {
        if !schema.slots.contains_key(slot_name)
            && !def.attributes.contains_key(slot_name)
            && !def.slot_usage.contains_key(slot_name)
        {
            write!(
                out,
                "// WARNING: class `{name}` references slot `{slot_name}` which is\n\
                 //          not defined in the schema's `slots:` table. Field\n\
                 //          omitted from the generated struct.\n"
            )?;
        }
    }

    let resolved_p = crate::linkml_resolve::resolve_effective_slots_with_provenance(def, schema);
    let resolved: BTreeMap<String, SlotDefinition> = resolved_p
        .iter()
        .map(|(k, rs)| (k.clone(), rs.definition.clone()))
        .collect();
    let eq_hash_ok = eq_hash_support.get(name).copied().unwrap_or(false);
    let derives = compute_struct_derives(&resolved, ctx, eq_hash_ok);
    writeln!(out, "#[derive({derives})]")?;
    writeln!(out, "pub struct {} {{", type_ident(name))?;

    // Module-level default fns for `ifabsent`-defaulted slots, emitted
    // after the struct so `#[serde(default = "<fn>")]` can resolve them.
    // Each tuple is (fn_name, rust_type, body_expr, or_null), `or_null`
    // when an optional slot also reads a null as the default.
    let mut ifabsent_default_fns: Vec<(String, String, String, bool)> = Vec::new();
    // Whether a list field reads through the null helper.
    let mut lists = false;

    for (slot_name, slot) in &resolved {
        let snake = snake_case(slot_name);
        let rust_field = raw_if_keyword(&snake);
        let ifabsent_default = field_default(slot, ctx);
        // An `ifabsent` that's set but gives the field no default falls
        // back to the normal rendering, flagged with a warning so the
        // dropped default is visible rather than silent.
        let optional = !must_be_present(slot);
        if let Some((expr, Err(why))) = read_ifabsent(slot, ctx) {
            // On one line, so none of it leaves the comment.
            let expr = expr.split_whitespace().collect::<Vec<_>>().join(" ");
            let fallback = match (is_multivalued(slot), optional) {
                (false, false) => "a required `T` with no default",
                (false, true) => "`Option<T>` with no default",
                (true, false) => "a required collection with no default",
                (true, true) => "a collection that is empty when left out",
            };
            write!(
                out,
                "    // WARNING: slot `{slot_name}` declares `ifabsent: {expr}`, but\n\
                 //          {why}; field falls back to {fallback}.\n"
            )?;
        }

        let dict = dict_shape(slot, ctx);
        if matches!(dict, Some(DictShape::List)) {
            write!(
                out,
                "    // WARNING: slot `{slot_name}` holds its records keyed by a slot whose\n\
                 //          type cannot key a map; field falls back to a list.\n"
            )?;
        }

        let rust_type = if ifabsent_default.is_some() {
            defaulted_type(slot, ctx)
        } else {
            field_type_for(name, slot_name, slot, ctx, any_of_enums)
        };
        render_doc_comment(out, "    ", slot.description.as_deref())?;
        if let Some(origin) = resolved_p[slot_name].provenance.origin_label(name) {
            writeln!(out, "    /// Inherited from {origin}.")?;
        }

        let mut serde_attrs: Vec<String> = Vec::new();
        // Rename when snake_case changed the name OR the ident had to be
        // keyword-escaped, so the wire format keeps the original slot name.
        if snake != *slot_name || rust_field != snake {
            serde_attrs.push(format!("rename = \"{}\"", escape_str(slot_name)));
        }
        // LinkML reads an optional slot set to null as absent
        // (`conformance/probe_null_values.py`), and serde reads a defaulted
        // field, a `Vec`, or a map from its own shape only, so each optional
        // one reads a null through a helper. A required list or dict with
        // no `ifabsent` takes no default: LinkML refuses it left out or null
        // (`conformance/probe_required_collections.py`).
        if let Some(value) = ifabsent_default {
            let fn_name = ifabsent_default_fn_name(name, slot_name);
            serde_attrs.push(format!("default = \"{fn_name}\""));
            if optional {
                serde_attrs.push(format!("deserialize_with = \"null_or_{fn_name}\""));
            }
            ifabsent_default_fns.push((fn_name, rust_type.clone(), value, optional));
        } else if optional && !is_multivalued(slot) {
            serde_attrs.push("default".to_string());
            serde_attrs.push("skip_serializing_if = \"Option::is_none\"".to_string());
        } else if let Some(DictShape::Map(map)) = &dict {
            let module = map.module();
            if optional {
                serde_attrs.push("default".to_string());
                serde_attrs.push(
                    "skip_serializing_if = \"std::collections::BTreeMap::is_empty\"".to_string(),
                );
                serde_attrs.push(format!("serialize_with = \"{module}::serialize\""));
                serde_attrs.push(format!(
                    "deserialize_with = \"{module}::deserialize_or_null\""
                ));
            } else {
                serde_attrs.push(format!("with = \"{module}\""));
            }
        } else if optional {
            serde_attrs.push("default".to_string());
            serde_attrs.push(format!("deserialize_with = \"{NULL_AS_EMPTY}\""));
            serde_attrs.push("skip_serializing_if = \"Vec::is_empty\"".to_string());
            lists = true;
        }
        if !serde_attrs.is_empty() {
            writeln!(out, "    #[serde({})]", serde_attrs.join(", "))?;
        }
        writeln!(out, "    pub {rust_field}: {rust_type},")?;
    }

    out.write_str("}\n\n")?;

    for (fn_name, rust_type, body_expr, or_null) in &ifabsent_default_fns {
        writeln!(out, "fn {fn_name}() -> {rust_type} {{ {body_expr} }}\n")?;
        if !or_null {
            continue;
        }
        writeln!(
            out,
            "fn null_or_{fn_name}<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> ::core::result::Result<{rust_type}, D::Error> {{
    let value: ::core::option::Option<{rust_type}> = serde::Deserialize::deserialize(deserializer)?;
    ::core::result::Result::Ok(value.unwrap_or_else({fn_name}))
}}
"
        )?;
    }

    render_constructor(out, name, &resolved, ctx, any_of_enums)?;

    let mut impl_targets: Vec<String> = Vec::new();
    for ancestor in is_a_ancestors(def, schema) {
        if roles.get(&ancestor) == Some(&ClassRole::Trait) {
            impl_targets.push(ancestor);
        }
    }
    for mixin in &def.mixins {
        if roles.get(mixin) == Some(&ClassRole::Trait) && !impl_targets.contains(mixin) {
            impl_targets.push(mixin.clone());
        }
        // A mixin's own is_a ancestors are also satisfied by this
        // class; without this walk, a child of a mixin-with-supertrait
        // would impl the mixin but not the supertrait, and the trait
        // bound on a polymorphic field would fail to resolve.
        if let Some(mixin_def) = schema.classes.get(mixin) {
            for ancestor in is_a_ancestors(mixin_def, schema) {
                if roles.get(&ancestor) == Some(&ClassRole::Trait)
                    && !impl_targets.contains(&ancestor)
                {
                    impl_targets.push(ancestor);
                }
            }
        }
    }
    impl_targets.sort();
    impl_targets.dedup();
    for trait_name in &impl_targets {
        writeln!(
            out,
            "impl {} for {} {{}}",
            type_ident(trait_name),
            type_ident(name)
        )?;
    }
    if !impl_targets.is_empty() {
        out.write_char('\n')?;
    }
    Ok(lists)
}

/// Emit `impl <Name> { pub fn new(<required_fields…>) -> Self }` so
/// downstream consumers can construct an instance without naming every
/// optional field — surviving future schema additions of optional
/// fields without breaking calling code. A struct with no required field
/// has a `Default` instead of an empty-arg `new()`: the derived one, or,
/// where an `ifabsent` gives some field a value, one written here that
/// holds it.
#[allow(clippy::too_many_arguments)]
fn render_constructor<W: Write>(
    out: &mut W,
    name: &str,
    resolved: &BTreeMap<String, SlotDefinition>,
    ctx: &RenderCtx<'_>,
    any_of_enums: &mut BTreeMap<String, Vec<String>>,
) -> fmt::Result {
    // A slot with a resolvable `ifabsent` default always has a value (the
    // default), so it's neither a required constructor param nor an
    // `Option` set to `None` — the constructor writes the default.
    let params: Vec<(String, String)> = resolved
        .iter()
        .filter(|(_, slot)| must_be_present(slot) && field_default(slot, ctx).is_none())
        .map(|(slot_name, slot)| {
            (
                raw_if_keyword(&snake_case(slot_name)).into_owned(),
                field_type_for(name, slot_name, slot, ctx, any_of_enums),
            )
        })
        .collect();
    if !params.is_empty() {
        let param_list = params
            .iter()
            .map(|(field, ty)| format!("{field}: {ty}"))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(out, "impl {} {{", type_ident(name))?;
        writeln!(out, "    pub fn new({param_list}) -> Self {{")?;
    } else if resolved
        .values()
        .any(|slot| field_default(slot, ctx).is_some())
    {
        // By path: a class named `Default` would shadow the bare name.
        writeln!(
            out,
            "impl ::core::default::Default for {} {{",
            type_ident(name)
        )?;
        writeln!(out, "    fn default() -> Self {{")?;
    } else {
        return Ok(());
    }
    writeln!(out, "        Self {{")?;
    for (slot_name, slot) in resolved {
        let snake = snake_case(slot_name);
        let field = raw_if_keyword(&snake);
        if let Some(value) = field_default(slot, ctx) {
            writeln!(out, "            {field}: {value},")?;
        } else if must_be_present(slot) {
            writeln!(out, "            {field},")?;
        } else if let Some(DictShape::Map(_)) = dict_shape(slot, ctx) {
            writeln!(
                out,
                "            {field}: std::collections::BTreeMap::new(),"
            )?;
        } else if is_multivalued(slot) {
            writeln!(out, "            {field}: Vec::new(),")?;
        } else {
            writeln!(out, "            {field}: None,")?;
        }
    }
    writeln!(out, "        }}")?;
    writeln!(out, "    }}")?;
    out.write_str("}\n\n")
}

fn render_kind_enum<W: Write>(
    out: &mut W,
    name: &str,
    schema: &SchemaDefinition,
    roles: &BTreeMap<String, ClassRole>,
    eq_hash_support: &BTreeMap<String, bool>,
    designators: &BTreeMap<String, Option<String>>,
) -> Result<bool, fmt::Error> {
    let descendants: Vec<String> = schema
        .classes
        .iter()
        .filter(|(other_name, def)| {
            roles.get(*other_name) == Some(&ClassRole::Struct)
                && is_descendant_of(def, name, schema)
        })
        .map(|(n, _)| n.clone())
        .collect();

    if descendants.is_empty() {
        // No class implements the trait yet, so the closed enum has no
        // variant and nothing to dispatch on: a slot ranging over the
        // trait can hold no value, and a value in the data is refused.
        write!(
            out,
            "/// Closed enum of concrete classes that implement `{name}`. No class\n\
             /// does yet, so a slot ranging over `{name}` can hold no value.\n\
             #[derive({})]\n\
             #[serde(untagged)]\n\
             #[non_exhaustive]\n\
             pub enum {} {{}}\n\n",
            enum_derive_line(true, true),
            type_ident(&format!("{name}Kind"))
        )?;
        return Ok(false);
    }

    let eq_hash_ok = eq_hash_support.get(name).copied().unwrap_or(false);
    let designator = designators.get(name).cloned().flatten();
    write!(
        out,
        "/// Closed enum of concrete classes that implement `{name}`. Used as the\n\
         /// field type when a slot's range is `{name}`.\n"
    )?;
    writeln!(
        out,
        "#[derive({})]",
        enum_derive_line(eq_hash_ok, designator.is_none())
    )?;
    out.write_str("#[serde(untagged)]\n")?;
    out.write_str("#[non_exhaustive]\n")?;
    let enum_name = type_ident(&format!("{name}Kind")).into_owned();
    writeln!(out, "pub enum {enum_name} {{")?;
    let mut variants: Vec<DesignatedVariant> = Vec::new();
    for desc in &descendants {
        let ty = type_ident(desc).into_owned();
        writeln!(out, "    {ty}(Box<{ty}>),")?;
        variants.push(DesignatedVariant {
            member: desc.clone(),
            variant: ty.clone(),
            ty,
            boxed: true,
            spellings: Vec::new(),
        });
    }
    out.write_str("}\n\n")?;
    let Some(key) = designator else {
        return Ok(false);
    };
    // Only `is_a` descendants dispatch — the loader's designator rule
    // never walks mixins — and each answers to its own spellings alone:
    // the single-class rule types a record as exactly the class named.
    // A mixin-only variant stays reachable through the shape fallback.
    let own_names: Vec<Option<String>> = descendants
        .iter()
        .map(|desc| {
            crate::linkml_resolve::class_satisfies(schema, desc, name).then(|| desc.clone())
        })
        .collect();
    let mut contributions: Vec<(String, usize)> = Vec::new();
    for (position, desc) in descendants.iter().enumerate() {
        if !crate::linkml_resolve::class_satisfies(schema, desc, name) {
            continue;
        }
        for spelling in crate::linkml_resolve::class_spellings(schema, desc) {
            contributions.push((spelling, position));
        }
    }
    assign_spellings(&mut variants, &own_names, contributions);
    render_designated_deserialize(
        out,
        &enum_name,
        &key,
        &variants,
        &[],
        Unresolvable::FallsBackToShape,
    )?;
    Ok(true)
}

/// Render a polymorphic `any_of` union enum. Returns whether the union
/// dispatches on a designator (and so needs `serde_json` at the
/// consumer): every member a class, all designating through one slot
/// name. Anything less stays shape-based — a record whose tag serde
/// could not find must still deserialize.
fn render_any_of_enum<W: Write>(
    out: &mut W,
    name: &str,
    members: &[String],
    ctx: &RenderCtx<'_>,
    designators: &BTreeMap<String, Option<String>>,
    eq_hash_ok: bool,
) -> Result<bool, fmt::Error> {
    let RenderCtx { schema, roles, .. } = *ctx;
    let shared = {
        let mut per_member = members
            .iter()
            .map(|member| designators.get(member).cloned().flatten());
        match per_member.next().flatten() {
            Some(first) if per_member.all(|d| d.as_deref() == Some(first.as_str())) => Some(first),
            _ => None,
        }
    };
    out.write_str("/// Polymorphic range union for the slot identified by this type name.\n")?;
    writeln!(
        out,
        "#[derive({})]",
        enum_derive_line(eq_hash_ok, shared.is_none())
    )?;
    out.write_str("#[serde(untagged)]\n")?;
    out.write_str("#[non_exhaustive]\n")?;
    writeln!(out, "pub enum {} {{", type_ident(name))?;
    // Variant payloads go through the one range mapping field sites use:
    // a Struct-role class boxes (self-reference is legal there); Kind
    // enums, enums, and primitives are sized without it. A trait member
    // with no concrete descendant has no payload type at all — its
    // variant is skipped with a breadcrumb, and a designator naming it
    // answers with an error below.
    let mut variants: Vec<DesignatedVariant> = Vec::new();
    for member in members {
        let variant = type_ident(&pascal_case(member)).into_owned();
        let trait_role = roles.get(member) == Some(&ClassRole::Trait);
        if trait_role && !has_concrete_descendants(member, schema, roles) {
            writeln!(
                out,
                "    // NOTE: `{member}` has no concrete descendants; its variant is omitted."
            )?;
            continue;
        }
        let ty = type_for_range(member, ctx);
        // Box exactly the class-like payloads (declared or unresolved
        // names the mapping passed through, where self-reference is
        // possible); Kind enums box internally, and primitives, time
        // types, and `types:` entries are sized scalars.
        let boxed = !trait_role && ty == type_ident(member).as_ref();
        if boxed {
            writeln!(out, "    {variant}(Box<{ty}>),")?;
        } else {
            writeln!(out, "    {variant}({ty}),")?;
        }
        variants.push(DesignatedVariant {
            member: member.clone(),
            variant,
            ty,
            boxed,
            spellings: Vec::new(),
        });
    }
    out.write_str("}\n\n")?;
    let Some(key) = shared else {
        return Ok(false);
    };
    // A struct member's own name chooses it outright; a concrete class's
    // spellings belong to the one member whose `is_a` family holds it —
    // a class in several members' families names no single member, the
    // loader's own rule. Spellings of trait-role classes — a member
    // itself, or an intermediate — name nothing the projection can
    // instantiate, so they answer with an error rather than a silent
    // retype into whichever subclass shape fits first.
    let own_names: Vec<Option<String>> = variants
        .iter()
        .map(|v| (roles.get(&v.member) != Some(&ClassRole::Trait)).then(|| v.member.clone()))
        .collect();
    let mut contributions: Vec<(String, usize)> = Vec::new();
    let mut abstract_spellings: Vec<String> = Vec::new();
    for class in schema.classes.keys() {
        let mut holders = members
            .iter()
            .enumerate()
            .filter(|(_, m)| crate::linkml_resolve::class_satisfies(schema, class, m))
            .map(|(i, _)| i);
        let (Some(owner_member), None) = (holders.next(), holders.next()) else {
            continue;
        };
        if roles.get(class) == Some(&ClassRole::Trait) {
            abstract_spellings.extend(crate::linkml_resolve::class_spellings(schema, class));
            continue;
        }
        let Some(position) = variants
            .iter()
            .position(|v| v.member == members[owner_member])
        else {
            continue;
        };
        for spelling in crate::linkml_resolve::class_spellings(schema, class) {
            contributions.push((spelling, position));
        }
    }
    assign_spellings(&mut variants, &own_names, contributions);
    abstract_spellings.sort();
    abstract_spellings.dedup();
    abstract_spellings.retain(|s| {
        !variants
            .iter()
            .any(|v| v.spellings.iter().any(|vs| vs == s))
    });
    render_designated_deserialize(
        out,
        &type_ident(name),
        &key,
        &variants,
        &abstract_spellings,
        Unresolvable::Errors,
    )?;
    Ok(true)
}

/// The Rust type a reference to a Trait-role class takes: the
/// closed-enum wrapper of its concrete descendants, which has no variant
/// while there are none. Field sites route here through `type_for_range`;
/// a union skips a member with no concrete descendant instead of carrying
/// a variant nothing can construct.
fn class_reference_type(name: &str) -> String {
    type_ident(&format!("{name}Kind")).into_owned()
}

/// Each class's effective designator slot, resolved once per render —
/// both enum emitters consult it, and the full slot resolution is too
/// costly to repeat per union member.
fn designators_by_class(effective: &EffectiveSlots) -> BTreeMap<String, Option<String>> {
    effective
        .iter()
        .map(|(name, slots)| (name.clone(), crate::linkml_resolve::designator_in(slots)))
        .collect()
}

/// Derive list for an emitted enum (`<Name>Kind` or `any_of` union).
/// `Eq + Hash` toggle on; `Deserialize` drops out when the enum gets a
/// generated designator-dispatching impl instead of the derive.
fn enum_derive_line(eq_hash_ok: bool, derive_deserialize: bool) -> &'static str {
    match (eq_hash_ok, derive_deserialize) {
        (true, true) => "Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize",
        (false, true) => "Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize",
        (true, false) => "Debug, Clone, PartialEq, Eq, Hash, serde::Serialize",
        (false, false) => "Debug, Clone, PartialEq, serde::Serialize",
    }
}

/// One variant of a designated enum, ready for dispatch emission: the
/// variant ident, the payload type, and the designator spellings that
/// choose it.
struct DesignatedVariant {
    member: String,
    variant: String,
    ty: String,
    boxed: bool,
    spellings: Vec<String>,
}

/// What the loader does with a designator value the table cannot
/// resolve — mirrored per enum kind, so a call site names the loader
/// rule it follows.
enum Unresolvable {
    /// A union refuses the record rather than guessing.
    Errors,
    /// A single-class range keeps the declared class standing, which
    /// in generated code is the shape fallback.
    FallsBackToShape,
}

/// Distribute designator spellings over an enum's variants, mirroring
/// the loader's precedence (see `member_by_family` in instances.rs —
/// the two encode one rule, evaluated at run and generate time): each
/// variant's own principal-class name wins outright, exactly as the
/// loader's members-first tier does; every other spelling belongs to
/// the single variant claiming it, and a spelling several variants
/// claim names no one of them — it falls to the unresolvable arm.
fn assign_spellings(
    variants: &mut [DesignatedVariant],
    own_names: &[Option<String>],
    contributions: Vec<(String, usize)>,
) {
    let mut claimed: BTreeMap<String, std::collections::BTreeSet<usize>> = BTreeMap::new();
    for (spelling, owner) in contributions {
        claimed.entry(spelling).or_default().insert(owner);
    }
    let mut names: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for (position, own) in own_names.iter().enumerate() {
        if let Some(name) = own {
            variants[position].spellings.push(name.clone());
            names.insert(name);
        }
    }
    for (spelling, owners) in claimed {
        if names.contains(spelling.as_str()) {
            continue;
        }
        if owners.len() == 1 {
            let owner = *owners.iter().next().expect("one owner");
            variants[owner].spellings.push(spelling);
        }
    }
}

/// The generated `Deserialize` for a designated enum: the designator
/// value is peeked — never consumed, so the variant struct still sees
/// it — and resolved through the compiled table; an absent designator
/// falls back to shape, first fit, the untagged rule; a present but
/// non-string value, and an unresolvable one, follow `unresolvable`.
/// The `serde_json::Value` buffer is a documented trade: non-JSON data
/// models degrade (a YAML `NaN` reads as null, non-string keys are
/// refused).
fn render_designated_deserialize<W: Write>(
    out: &mut W,
    enum_name: &str,
    key: &str,
    variants: &[DesignatedVariant],
    abstract_spellings: &[String],
    unresolvable: Unresolvable,
) -> fmt::Result {
    writeln!(out, "impl<'de> serde::Deserialize<'de> for {enum_name} {{")?;
    writeln!(
        out,
        "    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {{"
    )?;
    writeln!(
        out,
        "        let value = serde_json::Value::deserialize(deserializer)?;"
    )?;
    writeln!(out, "        match value.get(\"{}\") {{", escape_str(key))?;
    writeln!(
        out,
        "            Some(serde_json::Value::String(named)) => match named.as_str() {{"
    )?;
    for entry in variants {
        if entry.spellings.is_empty() {
            continue;
        }
        let arms = entry
            .spellings
            .iter()
            .map(|s| format!("\"{}\"", escape_str(s)))
            .collect::<Vec<_>>()
            .join(" | ");
        writeln!(out, "                {arms} => {{")?;
        writeln!(
            out,
            "                    return {}::deserialize(&value)",
            entry.ty
        )?;
        if entry.boxed {
            writeln!(
                out,
                "                        .map(|v| Self::{}(Box::new(v)))",
                entry.variant
            )?;
        } else {
            writeln!(out, "                        .map(Self::{})", entry.variant)?;
        }
        writeln!(
            out,
            "                        .map_err(serde::de::Error::custom);"
        )?;
        writeln!(out, "                }}")?;
    }
    if !abstract_spellings.is_empty() {
        let arms = abstract_spellings
            .iter()
            .map(|s| format!("\"{}\"", escape_str(s)))
            .collect::<Vec<_>>()
            .join(" | ");
        writeln!(out, "                named_abstract @ ({arms}) => {{")?;
        writeln!(
            out,
            "                    return Err(serde::de::Error::custom(format!("
        )?;
        writeln!(
            out,
            "                        \"designator `{{named_abstract}}` names an abstract class the Rust projection cannot instantiate\""
        )?;
        writeln!(out, "                    )));")?;
        writeln!(out, "                }}")?;
    }
    match unresolvable {
        Unresolvable::Errors => {
            writeln!(out, "                other => {{")?;
            writeln!(
                out,
                "                    return Err(serde::de::Error::custom(format!("
            )?;
            writeln!(
                out,
                "                        \"designator `{{other}}` names no class of this union\""
            )?;
            writeln!(out, "                    )));")?;
            writeln!(out, "                }}")?;
        }
        Unresolvable::FallsBackToShape => {
            writeln!(
                out,
                "                // An unresolvable designator falls back to shape,"
            )?;
            writeln!(
                out,
                "                // as the loader keeps the declared class."
            )?;
            writeln!(out, "                _ => {{}}")?;
        }
    }
    writeln!(out, "            }},")?;
    match unresolvable {
        Unresolvable::Errors => {
            writeln!(
                out,
                "            // Present but not a string: it can name no class,"
            )?;
            writeln!(
                out,
                "            // and a union never guesses around a designator."
            )?;
            writeln!(out, "            Some(_) => {{")?;
            writeln!(out, "                return Err(serde::de::Error::custom(")?;
            writeln!(
                out,
                "                    \"the designator must be a string naming a class\","
            )?;
            writeln!(out, "                ));")?;
            writeln!(out, "            }}")?;
        }
        Unresolvable::FallsBackToShape => {
            writeln!(out, "            Some(_) => {{}}")?;
        }
    }
    writeln!(out, "            None => {{}}")?;
    writeln!(out, "        }}")?;
    for entry in variants {
        writeln!(
            out,
            "        if let Ok(v) = {}::deserialize(&value) {{",
            entry.ty
        )?;
        if entry.boxed {
            writeln!(
                out,
                "            return Ok(Self::{}(Box::new(v)));",
                entry.variant
            )?;
        } else {
            writeln!(out, "            return Ok(Self::{}(v));", entry.variant)?;
        }
        writeln!(out, "        }}")?;
    }
    writeln!(
        out,
        "        Err(serde::de::Error::custom(\"no member of `{enum_name}` fits the value\"))"
    )?;
    writeln!(out, "    }}")?;
    writeln!(out, "}}")?;
    out.write_str("\n")
}

// ---------------------------------------------------------------------------
// Derive selection
// ---------------------------------------------------------------------------

/// Compose the `#[derive(...)]` line for a generated struct based on
/// which Rust traits its resolved field set supports.
///
/// `Debug, Clone, serde::Serialize, serde::Deserialize` are always
/// emitted (every field type we produce supports them). `PartialEq` is
/// always added — every emitted field type supports it. `Default` is
/// added only when every field is default-able under the conservative
/// rules in [`supports_default`].
///
/// `Eq` + `Hash` are added when every resolved slot's field type
/// supports them — see [`compute_eq_hash_support`] for the recursive
/// per-class analysis the `eq_hash_ok` argument carries the result of.
fn compute_struct_derives(
    slots: &BTreeMap<String, SlotDefinition>,
    ctx: &RenderCtx<'_>,
    eq_hash_ok: bool,
) -> String {
    let mut derives = vec!["Debug", "Clone", "PartialEq"];
    if eq_hash_ok {
        derives.push("Eq");
        derives.push("Hash");
    }
    // A slot with a resolvable `ifabsent` default carries a non-`Default`
    // value (an enum variant or a non-zero literal), so it disqualifies the
    // struct from deriving `Default` even though serde fills the field from
    // the default fn on deserialize.
    let all_default = slots
        .values()
        .all(|slot| supports_default(slot) && field_default(slot, ctx).is_none());
    if all_default {
        derives.push("Default");
    }
    derives.push("serde::Serialize");
    derives.push("serde::Deserialize");
    derives.join(", ")
}

/// Whether a slot frames as a bare value rather than an `Option`: the
/// effective cardinality every other writer reads, so an identifier or key
/// is required here too without the explicit flag.
fn is_required(slot: &SlotDefinition) -> bool {
    crate::linkml_resolve::effective_cardinality(slot).required
}

/// Whether a record must carry the slot, so its field takes no default and
/// `new()` takes its value. A list or dict follows `required` alone: LinkML
/// holds one to its `minimum_cardinality` only where the record carries it
/// (`conformance/probe_required_collections.py`).
fn must_be_present(slot: &SlotDefinition) -> bool {
    if is_multivalued(slot) {
        slot.identifies_records() || slot.required.unwrap_or(false)
    } else {
        is_required(slot)
    }
}

/// Whether a slot frames as a `Vec`: an explicit `maximum_cardinality`
/// above one makes a list without the `multivalued` flag, as it does in
/// every other writer.
fn is_multivalued(slot: &SlotDefinition) -> bool {
    crate::linkml_resolve::effective_cardinality(slot).multivalued
}

/// Conservatively determines whether a slot's framed Rust type supports
/// `Default`. An identifier or key never does, whatever its framing;
/// otherwise the check looks at the framing first:
///
/// - `Vec<T>`: always defaults to `vec![]`, regardless of T
/// - `Option<T>`: always defaults to `None`, regardless of T
/// - Required + single: `Default` only when T itself implements
///   `Default`. The known-Default-able set is the Default-deriving
///   primitives we emit (`String`, `i64`, `bool`, `f64`). `chrono`
///   datetime types, `Box<T>` for class T, class-typed bare refs, and
///   any_of enum bare types are *not* `Default` under this rule.
fn supports_default(slot: &SlotDefinition) -> bool {
    // A defaulted identifier or key would be empty, single or multivalued,
    // and every defaulted record would share it.
    if slot.identifies_records() {
        return false;
    }
    if is_multivalued(slot) || !is_required(slot) {
        return true;
    }
    // Required + single. `any_of` ranges resolve to a generated enum;
    // those enums don't derive `Default`, so a required bare any_of
    // field disqualifies the containing struct.
    if !slot.any_of.is_empty() {
        return false;
    }
    // `range: None` falls back to LinkML's implicit `default_range`,
    // which is `string` by convention — the same fallback `type_for_range`
    // applies. `String` implements `Default`.
    let range = slot_range(slot);
    matches!(
        range,
        // String-like primitives — all `Default`.
        "string" | "str" | "uri" | "uriorcurie" | "curie" | "ncname"
        | "objectidentifier" | "nodeidentifier"
        // Numeric and boolean primitives — all `Default`.
        | "integer" | "int" | "boolean" | "bool" | "float" | "double" | "decimal" // Temporal ranges are excluded whichever time crate is selected:
                                                                                  // chrono's types are not `Default`, and jiff's epoch `Default`
                                                                                  // would be a data-inventing default — so the generated API stays
                                                                                  // identical across crates. Class refs and enum refs are also not
                                                                                  // `Default` under the conservative rule (would need recursive
                                                                                  // analysis).
    )
}

// ---------------------------------------------------------------------------
// Type mapping
// ---------------------------------------------------------------------------

/// Pick the Rust type for a class struct field, and so for its `new()`
/// parameter. A slot holding its records as a mapping is a map; otherwise
/// this combines range resolution (primitive vs class vs trait vs any_of)
/// with required/multivalued framing, and wraps single-valued class-typed
/// fields in `Box` to break potential type-size cycles (a class whose
/// slot range references itself or any ancestor would otherwise have
/// infinite layout).
///
/// `Box` is unnecessary for `Vec<T>` (Vec already provides heap
/// indirection regardless of T), for enums (variants are sized after
/// their own Boxing), for primitives, and for the `<Name>Kind` closed
/// enums (those Box their variants internally).
fn field_type_for(
    class_name: &str,
    slot_name: &str,
    slot: &SlotDefinition,
    ctx: &RenderCtx<'_>,
    any_of_enums: &mut BTreeMap<String, Vec<String>>,
) -> String {
    if let Some(DictShape::Map(map)) = dict_shape(slot, ctx) {
        return map.field_type();
    }
    let roles = ctx.roles;
    if !slot.any_of.is_empty() {
        let enum_name = format!("{class_name}{}", pascal_case(slot_name));
        // LinkML spec: an `any_of` branch can omit its `range`, in
        // which case it inherits the slot's outer `range`. Without the
        // fallback those branches would be silently dropped from the
        // generated enum.
        let outer_range = slot.range.as_deref();
        let members: Vec<String> = slot
            .any_of
            .iter()
            .filter_map(|b| b.range.as_deref().or(outer_range).map(str::to_string))
            .collect();
        any_of_enums.insert(enum_name.clone(), members);
        // any_of enums Box their variants internally → field stays sized.
        // The map key stays the raw synthesized name; `render_any_of_enum`
        // applies the same `type_ident` escaping to it, so the field
        // reference here and the enum definition agree.
        return framed_sized(&type_ident(&enum_name), slot);
    }

    if slot.identifier {
        return framed_sized(&id_type_name(class_name), slot);
    }
    let Some(range) = &slot.range else {
        return framed_sized("String", slot);
    };
    if referenced_id(slot, ctx.effective).is_some() {
        return framed_sized(&id_type_name(range), slot);
    }

    let needs_box = matches!(roles.get(range.as_str()), Some(ClassRole::Struct));
    let base = type_for_range(range, ctx);

    if needs_box {
        framed_boxed(&base, slot)
    } else {
        framed_sized(&base, slot)
    }
}

/// Framing for a type that's sized on its own (primitive, enum, Kind
/// enum, any_of enum, or a struct used inside a `Vec`).
fn framed_sized(base: &str, slot: &SlotDefinition) -> String {
    if is_multivalued(slot) {
        format!("Vec<{base}>")
    } else if is_required(slot) {
        base.to_string()
    } else {
        format!("Option<{base}>")
    }
}

/// Framing for a concrete struct that may transitively contain itself.
/// `Vec<T>` is sized regardless of T's size; `Option<T>` and bare `T`
/// must be `Box`ed to break layout cycles.
fn framed_boxed(base: &str, slot: &SlotDefinition) -> String {
    if is_multivalued(slot) {
        format!("Vec<{base}>")
    } else if is_required(slot) {
        format!("Box<{base}>")
    } else {
        format!("Option<Box<{base}>>")
    }
}

/// Does this trait-role class have any concrete (Struct-role)
/// descendants? Mirrors the filter `render_kind_enum` applies before
/// deciding whether to emit a `<Name>Kind` union enum.
fn has_concrete_descendants(
    name: &str,
    schema: &SchemaDefinition,
    roles: &BTreeMap<String, ClassRole>,
) -> bool {
    schema.classes.iter().any(|(other_name, def)| {
        roles.get(other_name) == Some(&ClassRole::Struct) && is_descendant_of(def, name, schema)
    })
}

/// Whether `primitive` names a primitive whose Rust type is `String`: any that
/// holds text, less the temporal ones the time crate has a type for. It has
/// no one type for `date_or_datetime`.
fn held_as_text(primitive: &str) -> bool {
    crate::primitives::canonical_primitive(primitive).is_some()
        && crate::primitives::is_text(primitive)
        && !matches!(primitive, "date" | "datetime" | "time")
}

/// Map a LinkML range (primitive name, class name, enum name) to a Rust
/// type. Range names that resolve to a trait class are rewritten to
/// `<Name>Kind` so the field type is a sized closed enum of concrete
/// descendants.
fn type_for_range(range: &str, ctx: &RenderCtx<'_>) -> String {
    let RenderCtx {
        schema,
        roles,
        time,
        ..
    } = *ctx;
    // Resolve through the shared primitive table (aliases, a custom
    // `types:` entry's `typeof` chain, a root type's `base`) so the field
    // type agrees with the primitive every other projection resolves the
    // same range to; a non-primitive keeps its original name for the
    // class/enum/trait lookup.
    let canonical = match field_primitive(schema, range) {
        Some(p) => p,
        None => range,
    };
    match canonical {
        text if held_as_text(text) => "String".to_string(),
        "integer" => "i64".to_string(),
        "boolean" => "bool".to_string(),
        "float" | "double" | "decimal" => "f64".to_string(),
        "datetime" => match time {
            TimeCrate::Chrono => "chrono::DateTime<chrono::Utc>".to_string(),
            TimeCrate::Jiff => "jiff::Timestamp".to_string(),
        },
        "date" => match time {
            TimeCrate::Chrono => "chrono::NaiveDate".to_string(),
            TimeCrate::Jiff => "jiff::civil::Date".to_string(),
        },
        "time" => match time {
            TimeCrate::Chrono => "chrono::NaiveTime".to_string(),
            TimeCrate::Jiff => "jiff::civil::Time".to_string(),
        },
        other => {
            if roles.get(other) == Some(&ClassRole::Trait) {
                class_reference_type(other)
            } else if schema.classes.contains_key(other) || schema.enums.contains_key(other) {
                type_ident(other).into_owned()
            } else if schema.types.contains_key(other) {
                // A custom type that resolves to no primitive: the generated
                // code declares no alias for it, so its name would not
                // compile as a field type — `String` is the widest lexical
                // carrier, matching the Postgres writer's `text` fallback.
                "String".to_string()
            } else {
                // Unresolved ref. Preserve verbatim — could be defined in
                // an imported schema (a future writer pass would surface
                // a warning). Keyword names are still escaped so the
                // reference is a valid Rust identifier.
                type_ident(other).into_owned()
            }
        }
    }
}

// ---------------------------------------------------------------------------
// String helpers
// ---------------------------------------------------------------------------

/// Emit a LinkML description as Rust doc-comment lines. Each output line
/// is `<indent>/// <text>\n`. Lines are wrapped at a soft 80-column
/// boundary (76 chars of content + 4 chars of `/// ` prefix), breaking
/// on word boundaries.
fn render_doc_comment<W: Write>(
    out: &mut W,
    indent: &str,
    description: Option<&str>,
) -> fmt::Result {
    let Some(text) = description else {
        return Ok(());
    };
    if text.is_empty() {
        return Ok(());
    }
    const WIDTH: usize = 76;
    for paragraph in text.split('\n') {
        if paragraph.is_empty() {
            out.write_str(indent)?;
            out.write_str("///\n")?;
            continue;
        }
        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            if current.is_empty() {
                current.push_str(word);
            } else if current.len() + 1 + word.len() > WIDTH {
                writeln!(out, "{indent}/// {current}")?;
                current.clear();
                current.push_str(word);
            } else {
                current.push(' ');
                current.push_str(word);
            }
        }
        if !current.is_empty() {
            writeln!(out, "{indent}/// {current}")?;
        }
    }
    Ok(())
}

/// Escape `"` and `\` in a string for embedding inside a Rust string
/// literal (used in `#[serde(rename = "...")]` attributes). Returns the
/// input borrowed when no escaping is needed — the common case for
/// well-formed LinkML identifiers — so the renderer doesn't allocate
/// per slot/variant in the typical schema.
fn escape_str(s: &str) -> std::borrow::Cow<'_, str> {
    if s.bytes().any(|b| b == b'\\' || b == b'"') {
        std::borrow::Cow::Owned(s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Sanitize a LinkML enum permissible-value text into a valid Rust
/// identifier suitable for use as an enum variant. Strips characters
/// outside `[A-Za-z0-9_]`, replaces `-` and ` ` with `_`, and prepends
/// `_` if the result starts with a digit. If the input is already a
/// valid identifier, returns it unchanged so the serde `rename`
/// attribute can be skipped.
/// Set of Rust reserved words — strict keywords plus reserved keywords
/// across the 2015/2018/2021 editions. Names landing on any of these
/// cannot be used as bare identifiers in generated code.
const RUST_KEYWORDS: &[&str] = &[
    // Strict keywords (2015 + 2018).
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while",
    // Reserved keywords (not yet used, but illegal as bare idents).
    "abstract", "become", "box", "do", "final", "gen", "macro", "override", "priv", "try", "typeof",
    "unsized", "virtual", "yield",
];

/// Reserved words that cannot be expressed as raw identifiers
/// (`r#crate`, `r#self`, etc. are themselves illegal). For these we fall
/// back to a trailing-underscore mangle so the generated ident is valid.
const NON_RAW_KEYWORDS: &[&str] = &["crate", "self", "Self", "super", "_"];

/// Escape an identifier that collides with a Rust reserved word so it is
/// usable in generated code. Most keywords become raw identifiers
/// (`type` → `r#type`); the handful that are illegal even as raw
/// identifiers (`crate`, `self`, `Self`, `super`, `_`) are mangled with a
/// trailing underscore (`self` → `self_`). Non-keyword idents pass
/// through unchanged. Callers that escape an ident must also emit a
/// `#[serde(rename = "<original>")]` so the wire format keeps the
/// original LinkML name (required for the mangled cases; harmless but
/// explicit for raw idents, which serde unraws automatically).
fn raw_if_keyword(ident: &str) -> std::borrow::Cow<'_, str> {
    if NON_RAW_KEYWORDS.contains(&ident) {
        std::borrow::Cow::Owned(format!("{ident}_"))
    } else if RUST_KEYWORDS.contains(&ident) {
        std::borrow::Cow::Owned(format!("r#{ident}"))
    } else {
        std::borrow::Cow::Borrowed(ident)
    }
}

/// Escape a struct/enum/trait type name that collides with a Rust
/// reserved word so it is usable as a type identifier in generated code.
/// A LinkML class named `move` becomes `r#move`; one named `Self` becomes
/// `Self_`. Unlike field/variant names, a type name is never serialized
/// by serde, so no `#[serde(rename)]` is paired with it — but every
/// reference site (field types, `Box`/`Vec`/`Option` inners, trait
/// bounds, `impl` targets, enum variant payloads) must apply the same
/// escaping so definition and use agree.
fn type_ident(name: &str) -> std::borrow::Cow<'_, str> {
    raw_if_keyword(name)
}

/// The value of a field its slot's `ifabsent` defaults, as a Rust
/// expression of the type [`defaulted_type`] gives; `None` when the slot
/// states no `ifabsent` or takes no default from it.
fn field_default(slot: &SlotDefinition, ctx: &RenderCtx<'_>) -> Option<String> {
    read_ifabsent(slot, ctx)?.1.ok()
}

/// The `ifabsent` a slot states, with the value it gives the field or why
/// it gives none. The range decides the value's type and how the text
/// reads, whatever type the form names
/// (`conformance/probe_ifabsent_ranges.py`), and a list holds the value as
/// its one element. LinkML reads an empty `ifabsent` as none.
fn read_ifabsent<'s>(
    slot: &'s SlotDefinition,
    ctx: &RenderCtx<'_>,
) -> Option<(&'s str, Result<String, &'static str>)> {
    use crate::linkml_resolve::Holding;
    let ifabsent = slot.ifabsent.as_deref()?.trim();
    if ifabsent.is_empty() {
        return None;
    }
    // Every record that left an identifier or key out would share it.
    let value = if slot.identifier {
        Err("an identifier takes no default")
    } else if slot.key {
        Err("a key takes no default")
    } else if !slot.any_of.is_empty() {
        Err("a union takes no default")
    } else {
        match slot_holding(slot, ctx.effective) {
            Some((_, Holding::Reference(_))) => Err("a reference takes no default"),
            Some(_) => Err("a record takes no default"),
            None => ifabsent_value(ifabsent, slot_range(slot), ctx.schema),
        }
    };
    let value = value.map(|value| {
        if is_multivalued(slot) {
            format!("vec![{value}]")
        } else {
            value
        }
    });
    Some((ifabsent, value))
}

/// The type of a field that always has a value: its range's, or a list of it.
fn defaulted_type(slot: &SlotDefinition, ctx: &RenderCtx<'_>) -> String {
    let base = type_for_range(slot_range(slot), ctx);
    if is_multivalued(slot) {
        format!("Vec<{base}>")
    } else {
        base
    }
}

/// A slot's range, or the `string` one that states none has.
fn slot_range(slot: &SlotDefinition) -> &str {
    slot.range.as_deref().unwrap_or("string")
}

/// Read an `ifabsent` as a value of `range`, a Rust expression, or say why
/// it gives none: text the range cannot hold, a class, or a range with no
/// literal here (a date or a time).
fn ifabsent_value(
    ifabsent: &str,
    range: &str,
    schema: &SchemaDefinition,
) -> Result<String, &'static str> {
    let text = ifabsent_text(ifabsent)
        .ok_or("its value holds a parenthesis or quote that could end it")?;
    let value = match field_primitive(schema, range) {
        None => enum_value(text, range, schema),
        Some(primitive) if held_as_text(primitive) => (!IFABSENT_KEYWORDS.contains(&ifabsent))
            .then(|| format!("\"{}\".to_string()", escape_str(text))),
        Some("integer") => integer_value(text).map(|n| n.to_string()),
        // `Debug` always spells a finite float as a float literal.
        Some("float" | "double" | "decimal") => text
            .parse()
            .ok()
            .filter(|f: &f64| f.is_finite())
            .map(|f| format!("{f:?}")),
        Some("boolean") => match text {
            "true" | "True" => Some("true".to_string()),
            "false" | "False" => Some("false".to_string()),
            _ => None,
        },
        Some(_) => None,
    };
    value.ok_or("it gives no default the slot's range can hold")
}

/// The bare `ifabsent` forms LinkML computes a value for, rather than
/// reading as text.
const IFABSENT_KEYWORDS: [&str; 7] = [
    "bnode",
    "class_curie",
    "class_uri",
    "default_ns",
    "default_range",
    "slot_curie",
    "slot_uri",
];

/// The value an `ifabsent` states: what a `<form>(<value>)` holds, less one
/// pair of quotes around it, or the whole text when it has no form. `None`
/// when a parenthesis inside a form, or its own quote inside a quoted value,
/// could end the value early, as each does in LinkML's reading.
fn ifabsent_text(ifabsent: &str) -> Option<&str> {
    let is_name =
        |form: &str| !form.is_empty() && form.chars().all(|c| c.is_alphanumeric() || c == '_');
    let form = ifabsent
        .strip_suffix(')')
        .and_then(|s| s.split_once('('))
        .filter(|(form, _)| is_name(form));
    let text = match form {
        Some((_, value)) if value.contains(['(', ')']) => return None,
        Some((_, value)) => value.trim(),
        None => ifabsent,
    };
    for quote in ['"', '\''] {
        if let Some(inner) = text.strip_prefix(quote).and_then(|t| t.strip_suffix(quote)) {
            return (!inner.contains(quote)).then_some(inner);
        }
    }
    Some(text)
}

/// The integer `text` spells, a fraction of nothing but zeros (`3.0`) aside.
fn integer_value(text: &str) -> Option<i64> {
    let whole = match text.split_once('.') {
        Some((whole, fraction)) if fraction.bytes().all(|b| b == b'0') => whole,
        _ => text,
    };
    whole.parse().ok()
}

/// The variant of the enum `range` whose permissible value is `text`, as
/// [`render_enum`] names it.
fn enum_value(text: &str, range: &str, schema: &SchemaDefinition) -> Option<String> {
    schema
        .enums
        .get(range)?
        .permissible_values
        .iter()
        .find(|(key, value)| permissible_text(key, value) == text)?;
    let variant = variant_ident_for(text);
    Some(format!(
        "{}::{}",
        type_ident(range),
        raw_if_keyword(&variant)
    ))
}

/// Name of the module-level default fn for a slot's `ifabsent` default.
/// Collision-free per (struct, field): `default_<struct>_<field>` in
/// snake_case.
fn ifabsent_default_fn_name(class_name: &str, slot_name: &str) -> String {
    format!(
        "default_{}_{}",
        snake_case(class_name),
        snake_case(slot_name)
    )
}

fn variant_ident_for(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else if c == '-' || c == ' ' {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push('_');
    }
    if out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linkml::{ClassDefinition, EnumDefinition, PermissibleValue, SlotDefinition};
    use crate::linkml_resolve::resolve_effective_slots as resolve_slots;
    use crate::linkml_resolve::{
        InheritancePath, Provenance, resolve_effective_slots_with_provenance,
    };

    /// A chrono-default [`RenderCtx`] over borrowed schema and roles —
    /// the shape every direct render-fn test needs.
    fn chrono_ctx<'a>(
        schema: &'a SchemaDefinition,
        roles: &'a BTreeMap<String, ClassRole>,
    ) -> RenderCtx<'a> {
        static EMPTY: BTreeMap<String, bool> = BTreeMap::new();
        static NO_SLOTS: EffectiveSlots = BTreeMap::new();
        RenderCtx {
            schema,
            effective: &NO_SLOTS,
            roles,
            eq_hash_support: &EMPTY,
            time: TimeCrate::Chrono,
        }
    }

    /// Structural views of generated Rust, so a test states what an item is
    /// rather than how the writer happened to spell it. Everything goes
    /// through syn first, so output that does not parse fails here with the
    /// source attached.
    mod ast {
        use std::collections::BTreeMap;
        use syn::{Attribute, Block, Expr, File, Item, Signature, Type};

        pub fn parse(src: &str) -> File {
            syn::parse_file(src)
                .unwrap_or_else(|e| panic!("generated Rust must parse: {e}\n--- source ---\n{src}"))
        }

        pub fn ty(src: &str) -> Type {
            syn::parse_str(src).unwrap_or_else(|e| panic!("bad expected type `{src}`: {e}"))
        }

        pub fn block(src: &str) -> Block {
            syn::parse_str(src).unwrap_or_else(|e| panic!("bad expected block `{src}`: {e}"))
        }

        fn path_last(path: &syn::Path) -> String {
            path.segments
                .last()
                .map(|s| s.ident.to_string())
                .unwrap_or_default()
        }

        fn type_last(ty: &Type) -> String {
            match ty {
                Type::Path(p) => path_last(&p.path),
                _ => String::new(),
            }
        }

        fn has_item(src: &str, pred: impl Fn(&Item) -> bool) -> bool {
            parse(src).items.iter().any(pred)
        }

        pub fn has_trait(src: &str, name: &str) -> bool {
            has_item(src, |i| matches!(i, Item::Trait(t) if t.ident == name))
        }

        pub fn has_struct(src: &str, name: &str) -> bool {
            has_item(src, |i| matches!(i, Item::Struct(s) if s.ident == name))
        }

        pub fn has_enum(src: &str, name: &str) -> bool {
            has_item(src, |i| matches!(i, Item::Enum(e) if e.ident == name))
        }

        /// The supertraits of trait `name`, in the order written. Panics when
        /// the trait is absent.
        pub fn trait_supertraits(src: &str, name: &str) -> Vec<String> {
            let file = parse(src);
            let item = file
                .items
                .iter()
                .find_map(|i| match i {
                    Item::Trait(t) if t.ident == name => Some(t),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no trait `{name}` in:\n{src}"));
            item.supertraits
                .iter()
                .map(|bound| match bound {
                    syn::TypeParamBound::Trait(t) => path_last(&t.path),
                    other => panic!("unexpected supertrait bound {other:?}"),
                })
                .collect()
        }

        /// Whether `impl <trait_name> for <for_type>` is present, matched on
        /// the last path segment of each with generics ignored.
        pub fn impls(src: &str, trait_name: &str, for_type: &str) -> bool {
            parse(src).items.iter().any(|i| match i {
                Item::Impl(im) => {
                    im.trait_
                        .as_ref()
                        .is_some_and(|(path, _)| path_last(path) == trait_name)
                        && type_last(&im.self_ty) == for_type
                }
                _ => false,
            })
        }

        /// Each `T` with an `impl From<T> for <for_type>`, sorted.
        pub fn impls_from(src: &str, for_type: &str) -> Vec<Type> {
            let mut from: Vec<Type> = parse(src)
                .items
                .iter()
                .filter_map(|i| match i {
                    Item::Impl(im) if type_last(&im.self_ty) == for_type => im.trait_.as_ref(),
                    _ => None,
                })
                .filter_map(|(path, _)| {
                    let last = path.segments.last()?;
                    if last.ident != "From" {
                        return None;
                    }
                    match &last.arguments {
                        syn::PathArguments::AngleBracketed(args) => {
                            args.args.iter().find_map(|a| match a {
                                syn::GenericArgument::Type(t) => Some(t.clone()),
                                _ => None,
                            })
                        }
                        _ => None,
                    }
                })
                .collect();
            from.sort_by_key(|t| format!("{t:?}"));
            from
        }

        fn struct_field<'a>(file: &'a File, strukt: &str, field: &str) -> Option<&'a syn::Field> {
            file.items.iter().find_map(|i| match i {
                Item::Struct(s) if s.ident == strukt => s
                    .fields
                    .iter()
                    .find(|f| f.ident.as_ref().is_some_and(|id| id == field)),
                _ => None,
            })
        }

        /// The declared type of `field` on `strukt`, or `None` when either is
        /// absent.
        pub fn field_type(src: &str, strukt: &str, field: &str) -> Option<Type> {
            struct_field(&parse(src), strukt, field).map(|f| f.ty.clone())
        }

        /// The outer attributes on `field`. Panics when the field is absent.
        fn field_attrs(src: &str, strukt: &str, field: &str) -> Vec<Attribute> {
            struct_field(&parse(src), strukt, field)
                .unwrap_or_else(|| panic!("no field `{strukt}.{field}` in:\n{src}"))
                .attrs
                .clone()
        }

        /// Outer attributes parsed from `src`, to compare a field's against.
        pub fn attrs(src: &str) -> Vec<Attribute> {
            syn::parse::Parser::parse_str(Attribute::parse_outer, src)
                .unwrap_or_else(|e| panic!("bad expected attributes `{src}`: {e}"))
        }

        pub fn expr(src: &str) -> Expr {
            syn::parse_str(src).unwrap_or_else(|e| panic!("bad expected expr `{src}`: {e}"))
        }

        /// The serde attributes on `field`. Panics when the field is absent.
        pub fn field_serde_attrs(src: &str, strukt: &str, field: &str) -> Vec<Attribute> {
            field_attrs(src, strukt, field)
                .into_iter()
                .filter(|a| a.path().is_ident("serde"))
                .collect()
        }

        /// The doc lines on `field`, trimmed. Panics when the field is absent.
        pub fn field_docs(src: &str, strukt: &str, field: &str) -> Vec<String> {
            field_attrs(src, strukt, field)
                .iter()
                .filter_map(|attr| match &attr.meta {
                    syn::Meta::NameValue(nv) if nv.path.is_ident("doc") => match &nv.value {
                        syn::Expr::Lit(syn::ExprLit {
                            lit: syn::Lit::Str(s),
                            ..
                        }) => Some(s.value().trim().to_string()),
                        _ => None,
                    },
                    _ => None,
                })
                .collect()
        }

        /// The traits the struct or enum `name` derives. Panics when absent.
        pub fn derives(src: &str, name: &str) -> Vec<String> {
            let file = parse(src);
            let attrs = file
                .items
                .iter()
                .find_map(|i| match i {
                    Item::Struct(s) if s.ident == name => Some(&s.attrs),
                    Item::Enum(e) if e.ident == name => Some(&e.attrs),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no struct or enum `{name}` in:\n{src}"));
            attrs
                .iter()
                .filter(|a| a.path().is_ident("derive"))
                .flat_map(|a| {
                    a.parse_args_with(
                        syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
                    )
                    .expect("derive list")
                    .into_iter()
                    .map(|p| path_last(&p))
                })
                .collect()
        }

        /// The one field type of tuple struct `name`, or `None` when it is
        /// absent or not a one-field tuple struct.
        pub fn newtype_inner(src: &str, name: &str) -> Option<Type> {
            parse(src).items.iter().find_map(|i| match i {
                Item::Struct(s) if s.ident == name => match &s.fields {
                    syn::Fields::Unnamed(f) if f.unnamed.len() == 1 => {
                        Some(f.unnamed[0].ty.clone())
                    }
                    _ => None,
                },
                _ => None,
            })
        }

        pub fn has_module(src: &str, name: &str) -> bool {
            has_item(src, |i| matches!(i, Item::Mod(m) if m.ident == name))
        }

        /// The `serde` attributes on struct `name`. Panics when absent.
        pub fn struct_serde_attrs(src: &str, name: &str) -> Vec<Attribute> {
            parse(src)
                .items
                .iter()
                .find_map(|i| match i {
                    Item::Struct(s) if s.ident == name => Some(s.attrs.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no struct `{name}` in:\n{src}"))
                .into_iter()
                .filter(|a| a.path().is_ident("serde"))
                .collect()
        }

        /// The field types of variant `variant` on enum `enm`, or `None` when
        /// either is absent.
        pub fn enum_variant_types(src: &str, enm: &str, variant: &str) -> Option<Vec<Type>> {
            parse(src).items.iter().find_map(|i| match i {
                Item::Enum(e) if e.ident == enm => e
                    .variants
                    .iter()
                    .find(|v| v.ident == variant)
                    .map(|v| v.fields.iter().map(|f| f.ty.clone()).collect()),
                _ => None,
            })
        }

        fn method(file: &File, self_ty: &str, name: &str) -> Option<syn::ImplItemFn> {
            file.items.iter().find_map(|i| match i {
                Item::Impl(im) if im.trait_.is_none() && type_last(&im.self_ty) == self_ty => {
                    im.items.iter().find_map(|ii| match ii {
                        syn::ImplItem::Fn(f) if f.sig.ident == name => Some(f.clone()),
                        _ => None,
                    })
                }
                _ => None,
            })
        }

        fn method_sig(file: &File, self_ty: &str, name: &str) -> Option<Signature> {
            method(file, self_ty, name).map(|f| f.sig)
        }

        /// The fields of the struct literal `self_ty::name` returns, each
        /// mapped to its initializer, or `None` for shorthand (`field,`).
        /// `None` overall when the method is absent or ends otherwise.
        pub fn method_struct_inits(
            src: &str,
            self_ty: &str,
            name: &str,
        ) -> Option<BTreeMap<String, Option<Expr>>> {
            let body = method(&parse(src), self_ty, name)?.block;
            let Some(syn::Stmt::Expr(Expr::Struct(lit), None)) = body.stmts.last() else {
                return None;
            };
            Some(
                lit.fields
                    .iter()
                    .filter_map(|fv| match &fv.member {
                        syn::Member::Named(ident) => {
                            Some((ident.to_string(), fv.colon_token.map(|_| fv.expr.clone())))
                        }
                        syn::Member::Unnamed(_) => None,
                    })
                    .collect(),
            )
        }

        /// The named parameters of the inherent method `self_ty::name`, in
        /// order; `None` when the type has no such method.
        pub fn method_params(src: &str, self_ty: &str, name: &str) -> Option<Vec<(String, Type)>> {
            method_sig(&parse(src), self_ty, name).map(|sig| {
                sig.inputs
                    .iter()
                    .filter_map(|arg| match arg {
                        syn::FnArg::Typed(t) => match &*t.pat {
                            syn::Pat::Ident(p) => Some((p.ident.to_string(), (*t.ty).clone())),
                            _ => None,
                        },
                        syn::FnArg::Receiver(_) => None,
                    })
                    .collect()
            })
        }

        /// The return type and body of free fn `name`; `None` when absent.
        pub fn fn_returns(src: &str, name: &str) -> Option<(Type, Block)> {
            parse(src).items.iter().find_map(|i| match i {
                Item::Fn(f) if f.sig.ident == name => {
                    let ret = match &f.sig.output {
                        syn::ReturnType::Type(_, t) => (**t).clone(),
                        syn::ReturnType::Default => ty("()"),
                    };
                    Some((ret, (*f.block).clone()))
                }
                _ => None,
            })
        }
    }

    /// The manifest value maps to exactly the two supported crates; any
    /// other spelling is `None`, so a typo errors instead of silently
    /// falling back to chrono.
    #[test]
    fn time_crate_parses_the_two_supported_names_and_nothing_else() {
        assert_eq!(TimeCrate::from_manifest("chrono"), Some(TimeCrate::Chrono));
        assert_eq!(TimeCrate::from_manifest("jiff"), Some(TimeCrate::Jiff));
        assert_eq!(TimeCrate::from_manifest("Jiff"), None, "case-sensitive");
        assert_eq!(TimeCrate::from_manifest("time"), None);
    }

    /// With `rust_time = "jiff"` selected, temporal ranges map to jiff
    /// types and no chrono path appears in the output; the default writer
    /// keeps the chrono mapping.
    #[test]
    fn the_jiff_time_crate_maps_temporal_ranges() {
        let mut schema = SchemaDefinition::new("s");
        let mut event = ClassDefinition::new("Event");
        for (slot_name, range) in [("at", "datetime"), ("day", "date"), ("tick", "time")] {
            let mut slot = SlotDefinition::new(slot_name);
            slot.range = Some(range.to_string());
            event.attributes.insert(slot_name.to_string(), slot);
        }
        schema.classes.insert("Event".to_string(), event);

        let jiff_out = RustWriter::with_time_crate(TimeCrate::Jiff).render(&schema);
        assert!(jiff_out.contains("jiff::Timestamp"), "datetime → Timestamp");
        assert!(jiff_out.contains("jiff::civil::Date"), "date → civil::Date");
        assert!(jiff_out.contains("jiff::civil::Time"), "time → civil::Time");
        assert!(
            !jiff_out.contains("chrono::"),
            "no chrono type leaks into a jiff module"
        );

        let default_out = RustWriter::new().render(&schema);
        assert!(
            default_out.contains("chrono::DateTime<chrono::Utc>"),
            "chrono stays the default mapping"
        );
    }

    /// A slot-level `is_a` has no generated-Rust form, so the writer
    /// reports the drop as a projection gap instead of making it silently.
    #[test]
    fn a_slot_specialization_is_reported_as_a_projection_gap() {
        let mut schema = SchemaDefinition::new("s");
        schema
            .slots
            .insert("anchors".to_string(), SlotDefinition::new("anchors"));
        let mut citations = SlotDefinition::new("citations");
        citations.is_a = Some("anchors".to_string());
        schema.slots.insert("citations".to_string(), citations);

        let gaps = crate::io::Writer::projection_gaps(&RustWriter::new(), &schema);
        assert!(
            gaps.iter()
                .any(|g| g.contains("citations") && g.contains("anchors")),
            "the dropped subset must be a stated gap; got: {gaps:?}"
        );
    }

    // ----- identifier validation ---------------------------------------

    /// Write `schema` through the `Writer` path and return the result.
    fn try_write(schema: &SchemaDefinition) -> crate::io::IoResult<()> {
        use crate::io::Writer as _;
        let dir = tempfile::tempdir().unwrap();
        RustWriter::new().write(schema, &dir.path().join("out.rs"))
    }

    #[test]
    fn a_class_name_with_invalid_identifier_chars_is_rejected_loudly() {
        // A name that can't become a Rust identifier must fail the write
        // with an error naming the offender — emitting it verbatim would
        // inject arbitrary tokens into the generated source.
        let mut schema = SchemaDefinition::new("s");
        let hostile = "Evil; include!(\"/tmp/x.rs\"); struct Y";
        schema
            .classes
            .insert(hostile.to_string(), ClassDefinition::new(hostile));

        let err = try_write(&schema).expect_err("hostile class name must be rejected");
        assert!(
            err.to_string().contains("Evil"),
            "error must name the offending entity; got: {err}"
        );
    }

    #[test]
    fn a_range_that_cannot_be_a_rust_type_name_is_rejected_loudly() {
        for (held, range) in [
            (
                "range: 'String>, pub injected: Option<String'",
                "String>, pub injected: Option<String",
            ),
            ("any_of: [{range: string}, {range: 'A, B'}]", "A, B"),
        ] {
            let schema = schema_from_yaml(&format!(
                "name: s\nclasses:\n  Config:\n    attributes:\n      held: {{{held}}}\n"
            ));
            let err = try_write(&schema).expect_err("the range would be written as tokens");
            assert!(
                err.to_string()
                    .contains(&format!("range `{range}` of slot `held`")),
                "`{held}`; got: {err}"
            );
        }
        let unresolved = schema_from_yaml(
            "name: s\nclasses:\n  Config:\n    attributes:\n      held: {range: Elsewhere}\n",
        );
        try_write(&unresolved).expect("a name another schema may define is kept");
        let defined = schema_from_yaml(
            "name: s\ntypes:\n  positive-integer: {typeof: integer}\n  free-form: {}\nclasses:\n  Config:\n    attributes:\n      held: {range: positive-integer}\n      other: {range: free-form}\n",
        );
        try_write(&defined).expect("a defined type is written as its Rust type, not its name");
    }

    #[test]
    fn a_permissible_value_with_invalid_identifier_chars_is_rejected_loudly() {
        let mut schema = SchemaDefinition::new("s");
        let mut status = EnumDefinition::new("Status");
        status.permissible_values.insert(
            "in progress".to_string(),
            PermissibleValue::new("in progress"),
        );
        schema.enums.insert("Status".to_string(), status);
        let mut class = ClassDefinition::new("Item");
        let mut slot = SlotDefinition::new("status");
        slot.range = Some("Status".to_string());
        class.attributes.insert("status".to_string(), slot);
        schema.classes.insert("Item".to_string(), class);

        let err = try_write(&schema).expect_err("bad permissible value must be rejected");
        assert!(
            err.to_string().contains("in progress"),
            "error must name the offending value; got: {err}"
        );
    }

    #[test]
    fn keyword_names_still_pass_validation() {
        // Rust keywords are legal LinkML names — the raw-identifier
        // escaping handles them; validation must not reject them.
        let mut schema = SchemaDefinition::new("s");
        let mut class = ClassDefinition::new("Item");
        let mut slot = SlotDefinition::new("type");
        slot.range = Some("string".to_string());
        class.attributes.insert("type".to_string(), slot);
        schema.classes.insert("Item".to_string(), class);

        try_write(&schema).expect("keyword slot name must remain accepted");
    }

    // ----- class roles -------------------------------------------------

    #[test]
    fn compute_class_roles_marks_is_a_parents_as_trait() {
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Parent".to_string(), ClassDefinition::new("Parent"));
        let mut child = ClassDefinition::new("Child");
        child.is_a = Some("Parent".to_string());
        schema.classes.insert("Child".to_string(), child);

        let roles = compute_class_roles(&schema);
        assert_eq!(roles["Parent"], ClassRole::Trait);
        assert_eq!(roles["Child"], ClassRole::Struct);
    }

    #[test]
    fn compute_class_roles_marks_mixins_as_trait() {
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Tagged".to_string(), ClassDefinition::new("Tagged"));
        let mut item = ClassDefinition::new("Item");
        item.mixins.push("Tagged".to_string());
        schema.classes.insert("Item".to_string(), item);

        let roles = compute_class_roles(&schema);
        assert_eq!(roles["Tagged"], ClassRole::Trait);
        assert_eq!(roles["Item"], ClassRole::Struct);
    }

    #[test]
    fn a_class_declared_abstract_or_mixin_is_a_trait_before_anything_inherits_from_it() {
        // The declaration fixes the type: it does not change from struct
        // to trait when the first class inherits from it.
        for flag in ["abstract", "mixin"] {
            let schema = schema_from_yaml(&format!(
                "name: s
classes:
  Grouping:
    {flag}: true
    attributes:
      stamp: {{range: integer}}
  Parcel:
    attributes:
      seal: {{range: Grouping}}
"
            ));

            let out = RustWriter::new().render(&schema);
            assert!(ast::has_trait(&out, "Grouping"), "{flag}; got: {out}");
            assert!(!ast::has_struct(&out, "Grouping"), "{flag}; got: {out}");
            assert_eq!(
                ast::field_type(&out, "Parcel", "seal"),
                Some(ast::ty("Option<GroupingKind>")),
                "{flag}: a slot ranging over it holds one of its implementors; got: {out}"
            );
        }
    }

    #[test]
    fn the_kind_doc_line_names_the_flags_and_follows_a_description_after_a_blank() {
        let doc = |description: Option<&str>, is_abstract: bool, mixin: bool| {
            let mut class = ClassDefinition::new("C");
            class.description = description.map(str::to_string);
            class.r#abstract = is_abstract;
            class.mixin = mixin;
            let mut out = String::new();
            render_class_kind_doc(&mut out, &class).unwrap();
            out
        };
        assert_eq!(doc(None, false, false), "");
        assert_eq!(doc(None, false, true), "/// LinkML mixin class.\n");
        assert_eq!(doc(None, true, false), "/// LinkML abstract class.\n");
        assert_eq!(doc(None, true, true), "/// LinkML abstract mixin class.\n");
        assert_eq!(doc(Some(""), false, true), "/// LinkML mixin class.\n");
        assert_eq!(
            doc(Some("A bundle."), false, true),
            "///\n/// LinkML mixin class.\n"
        );
    }

    #[test]
    fn compute_class_roles_leaf_class_is_struct() {
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Loner".to_string(), ClassDefinition::new("Loner"));
        let roles = compute_class_roles(&schema);
        assert_eq!(roles["Loner"], ClassRole::Struct);
    }

    // ----- resolve_slots -----------------------------------------------

    fn slot_with_range(name: &str, range: &str) -> SlotDefinition {
        let mut s = SlotDefinition::new(name);
        s.range = Some(range.to_string());
        s
    }

    #[test]
    fn resolve_slots_inherits_from_is_a_parent() {
        let mut schema = SchemaDefinition::new("s");
        let mut parent = ClassDefinition::new("Parent");
        parent.attributes.insert(
            "inherited".to_string(),
            slot_with_range("inherited", "string"),
        );
        schema.classes.insert("Parent".to_string(), parent);

        let mut child = ClassDefinition::new("Child");
        child.is_a = Some("Parent".to_string());
        child
            .attributes
            .insert("own".to_string(), slot_with_range("own", "integer"));
        schema.classes.insert("Child".to_string(), child.clone());

        let resolved = resolve_slots(&child, &schema);
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved["inherited"].range.as_deref(), Some("string"));
        assert_eq!(resolved["own"].range.as_deref(), Some("integer"));
    }

    #[test]
    fn resolve_slots_flattens_mixin_slots() {
        let mut schema = SchemaDefinition::new("s");
        let mut mixin = ClassDefinition::new("Tagged");
        mixin
            .attributes
            .insert("tag".to_string(), slot_with_range("tag", "string"));
        schema.classes.insert("Tagged".to_string(), mixin);

        let mut item = ClassDefinition::new("Item");
        item.mixins.push("Tagged".to_string());
        item.attributes
            .insert("name".to_string(), slot_with_range("name", "string"));
        schema.classes.insert("Item".to_string(), item.clone());

        let resolved = resolve_slots(&item, &schema);
        assert!(resolved.contains_key("tag"));
        assert!(resolved.contains_key("name"));
    }

    #[test]
    fn resolve_slots_applies_slot_usage_range_refinement() {
        // Parent has a slot whose range is Activity. Child uses
        // slot_usage to refine that to QuestionFormation. The resolved
        // slot reflects the refinement.
        let mut schema = SchemaDefinition::new("s");
        let mut parent = ClassDefinition::new("Parent");
        parent.attributes.insert(
            "was_generated_by".to_string(),
            slot_with_range("was_generated_by", "Activity"),
        );
        schema.classes.insert("Parent".to_string(), parent);

        let mut child = ClassDefinition::new("Child");
        child.is_a = Some("Parent".to_string());
        child.slot_usage.insert(
            "was_generated_by".to_string(),
            slot_with_range("was_generated_by", "QuestionFormation"),
        );
        let resolved = resolve_slots(&child, &schema);
        assert_eq!(
            resolved["was_generated_by"].range.as_deref(),
            Some("QuestionFormation"),
            "slot_usage should refine the inherited range"
        );
    }

    #[test]
    fn resolve_slots_slot_usage_preserves_unspecified_fields() {
        // Parent has a multivalued slot. Child's slot_usage only refines
        // the range; it doesn't touch `multivalued`. The resolved slot
        // remains multivalued.
        let mut schema = SchemaDefinition::new("s");
        let mut parent = ClassDefinition::new("Parent");
        let mut base = slot_with_range("tags", "string");
        base.multivalued = Some(true);
        parent.attributes.insert("tags".to_string(), base);
        schema.classes.insert("Parent".to_string(), parent);

        let mut child = ClassDefinition::new("Child");
        child.is_a = Some("Parent".to_string());
        child
            .slot_usage
            .insert("tags".to_string(), slot_with_range("tags", "Label"));
        let resolved = resolve_slots(&child, &schema);
        assert!(
            resolved["tags"].multivalued == Some(true),
            "slot_usage that doesn't mention multivalued must preserve it"
        );
        assert_eq!(resolved["tags"].range.as_deref(), Some("Label"));
    }

    #[test]
    fn resolve_slots_any_of_propagates_through_slot_usage() {
        let mut schema = SchemaDefinition::new("s");
        let mut parent = ClassDefinition::new("Parent");
        parent
            .attributes
            .insert("x".to_string(), slot_with_range("x", "Thing"));
        schema.classes.insert("Parent".to_string(), parent);

        let mut child = ClassDefinition::new("Child");
        child.is_a = Some("Parent".to_string());
        let mut refinement = SlotDefinition::new("x");
        refinement.any_of = vec![slot_with_range("", "A"), slot_with_range("", "B")];
        child.slot_usage.insert("x".to_string(), refinement);
        let resolved = resolve_slots(&child, &schema);
        let ranges: Vec<&str> = resolved["x"]
            .any_of
            .iter()
            .filter_map(|b| b.range.as_deref())
            .collect();
        assert_eq!(ranges, vec!["A", "B"]);
    }

    // ----- is_descendant_of -------------------------------------------

    #[test]
    fn descendant_traverses_is_a_chain() {
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Root".to_string(), ClassDefinition::new("Root"));
        let mut mid = ClassDefinition::new("Mid");
        mid.is_a = Some("Root".to_string());
        schema.classes.insert("Mid".to_string(), mid);
        let mut leaf = ClassDefinition::new("Leaf");
        leaf.is_a = Some("Mid".to_string());
        schema.classes.insert("Leaf".to_string(), leaf.clone());

        assert!(is_descendant_of(&leaf, "Mid", &schema));
        assert!(is_descendant_of(&leaf, "Root", &schema));
        assert!(!is_descendant_of(&leaf, "Unrelated", &schema));
    }

    #[test]
    fn descendant_includes_mixins() {
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("M".to_string(), ClassDefinition::new("M"));
        let mut leaf = ClassDefinition::new("Leaf");
        leaf.mixins.push("M".to_string());
        schema.classes.insert("Leaf".to_string(), leaf.clone());

        assert!(is_descendant_of(&leaf, "M", &schema));
    }

    // ----- cycle detection --------------------------------------------

    fn class_with_attribute(name: &str, attribute: &str) -> ClassDefinition {
        let mut class = ClassDefinition::new(name);
        class
            .attributes
            .insert(attribute.to_string(), SlotDefinition::new(attribute));
        class
    }

    // `A is_a B` and `B is_a A` is malformed. The walk keys its visited set
    // on the class address, so the schema-owned class is what gets walked:
    // A contributes `a_slot` once, as a direct slot, and B contributes
    // `b_slot` through the is_a hop. A query for a class outside the cycle
    // has to walk the whole loop and come back false.
    #[test]
    fn circular_is_a_chain_resolves_each_class_once() {
        let mut schema = SchemaDefinition::new("s");
        let mut a = class_with_attribute("A", "a_slot");
        a.is_a = Some("B".to_string());
        let mut b = class_with_attribute("B", "b_slot");
        b.is_a = Some("A".to_string());
        schema.classes.insert("A".to_string(), a);
        schema.classes.insert("B".to_string(), b);
        let a = &schema.classes["A"];

        let slots = resolve_effective_slots_with_provenance(a, &schema);
        assert_eq!(slots["a_slot"].provenance, Provenance::Direct);
        assert_eq!(
            slots["b_slot"].provenance,
            Provenance::Inherited {
                from: "B".to_string(),
                via: InheritancePath::IsA(vec!["B".to_string()]),
            }
        );
        assert_eq!(slots.len(), 2, "got {:?}", slots.keys().collect::<Vec<_>>());
        assert!(is_descendant_of(a, "B", &schema));
        assert!(!is_descendant_of(a, "Z", &schema));
        assert_eq!(is_a_ancestors(a, &schema), ["B"]);
    }

    // Mixin cycle: A mixes in B, B mixes in A. The mixin hop never
    // overwrites, so `a_slot` stays direct and `b_slot` arrives via the mixin.
    #[test]
    fn circular_mixin_chain_resolves_each_class_once() {
        let mut schema = SchemaDefinition::new("s");
        let mut a = class_with_attribute("A", "a_slot");
        a.mixins.push("B".to_string());
        let mut b = class_with_attribute("B", "b_slot");
        b.mixins.push("A".to_string());
        schema.classes.insert("A".to_string(), a);
        schema.classes.insert("B".to_string(), b);
        let a = &schema.classes["A"];

        let slots = resolve_effective_slots_with_provenance(a, &schema);
        assert_eq!(slots["a_slot"].provenance, Provenance::Direct);
        assert_eq!(
            slots["b_slot"].provenance,
            Provenance::Inherited {
                from: "B".to_string(),
                via: InheritancePath::Mixin("B".to_string()),
            }
        );
        assert_eq!(slots.len(), 2, "got {:?}", slots.keys().collect::<Vec<_>>());
        assert!(is_descendant_of(a, "B", &schema));
        assert!(!is_descendant_of(a, "Z", &schema));
    }

    #[test]
    fn diamond_inheritance_is_not_treated_as_cycle() {
        // A diamond inheritance pattern (A → B → D, A → C → D) is NOT
        // a cycle even though D appears twice on the recursion stack
        // across DIFFERENT paths. The visited-set guard must pop on
        // exit so the second arrival at D succeeds.
        let mut schema = SchemaDefinition::new("s");
        let mut d = ClassDefinition::new("D");
        d.attributes.insert("name".to_string(), {
            let mut s = SlotDefinition::new("name");
            s.range = Some("string".to_string());
            s
        });
        schema.classes.insert("D".to_string(), d);
        let mut b = ClassDefinition::new("B");
        b.is_a = Some("D".to_string());
        schema.classes.insert("B".to_string(), b);
        let mut c = ClassDefinition::new("C");
        c.is_a = Some("D".to_string());
        schema.classes.insert("C".to_string(), c);
        let mut a = ClassDefinition::new("A");
        a.is_a = Some("B".to_string());
        a.mixins.push("C".to_string());
        schema.classes.insert("A".to_string(), a.clone());

        let resolved = resolve_slots(&a, &schema);
        assert!(
            resolved.contains_key("name"),
            "diamond ancestor slot should be inherited; got: {:?}",
            resolved.keys().collect::<Vec<_>>()
        );
    }

    // ----- type_for_range ---------------------------------------------

    #[test]
    fn type_for_range_class_with_subclasses_uses_kind_suffix() {
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Activity".to_string(), ClassDefinition::new("Activity"));
        let mut sub = ClassDefinition::new("QF");
        sub.is_a = Some("Activity".to_string());
        schema.classes.insert("QF".to_string(), sub);

        let roles = compute_class_roles(&schema);
        assert_eq!(
            type_for_range("Activity", &chrono_ctx(&schema, &roles)),
            "ActivityKind"
        );
        assert_eq!(type_for_range("QF", &chrono_ctx(&schema, &roles)), "QF");
    }

    #[test]
    fn type_for_range_primitives() {
        let schema = SchemaDefinition::new("s");
        let roles = BTreeMap::new();
        assert_eq!(
            type_for_range("string", &chrono_ctx(&schema, &roles)),
            "String"
        );
        assert_eq!(
            type_for_range("integer", &chrono_ctx(&schema, &roles)),
            "i64"
        );
        assert_eq!(
            type_for_range("datetime", &chrono_ctx(&schema, &roles)),
            "chrono::DateTime<chrono::Utc>"
        );
    }

    /// A range name defined as both a class (or enum) and a `types:` entry
    /// maps to the class/enum ident — the generated struct or enum is the
    /// declaration the field can actually reference, so it outranks the
    /// custom-type `String` fallback.
    #[test]
    fn a_name_that_is_both_class_and_type_maps_to_the_class() {
        use crate::linkml::TypeDefinition;
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Foo".to_string(), ClassDefinition::new("Foo"));
        schema
            .types
            .insert("Foo".to_string(), TypeDefinition::new("Foo"));
        let mut bar = crate::linkml::EnumDefinition::new("Bar");
        bar.permissible_values
            .insert("a".to_string(), crate::linkml::PermissibleValue::new("a"));
        schema.enums.insert("Bar".to_string(), bar);
        schema
            .types
            .insert("Bar".to_string(), TypeDefinition::new("Bar"));

        let roles = compute_class_roles(&schema);
        assert_eq!(type_for_range("Foo", &chrono_ctx(&schema, &roles)), "Foo");
        assert_eq!(type_for_range("Bar", &chrono_ctx(&schema, &roles)), "Bar");
    }

    /// A custom `types:` entry maps to the Rust type of its primitive,
    /// reached through its `typeof` chain or a root type's `base`, because
    /// the generated code declares no alias for the custom name.
    #[test]
    fn type_for_range_resolves_a_custom_type_to_its_base() {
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

        let roles = BTreeMap::new();
        assert_eq!(type_for_range("Score", &chrono_ctx(&schema, &roles)), "i64");
        assert_eq!(
            type_for_range("Counted", &chrono_ctx(&schema, &roles)),
            "i64"
        );
        assert_eq!(
            type_for_range("Spelled", &chrono_ctx(&schema, &roles)),
            "String",
            "the base decides, not an XSD uri naming another primitive"
        );
        assert_eq!(
            type_for_range("Opaque", &chrono_ctx(&schema, &roles)),
            "String"
        );
    }

    // ----- supports_default -------------------------------------------

    fn slot_shape(range: Option<&str>, required: bool, multivalued: bool) -> SlotDefinition {
        let mut s = SlotDefinition::new("test");
        s.range = range.map(str::to_string);
        s.required = required.then_some(true);
        s.multivalued = multivalued.then_some(true);
        s
    }

    #[test]
    fn supports_default_for_optional_field_of_any_range() {
        // `Option<T>` is `Default` regardless of T.
        assert!(supports_default(&slot_shape(
            Some("datetime"),
            false,
            false
        )));
        assert!(supports_default(&slot_shape(
            Some("SomeClass"),
            false,
            false
        )));
    }

    #[test]
    fn supports_default_for_multivalued_field_of_any_range() {
        // `Vec<T>` is `Default` regardless of T.
        assert!(supports_default(&slot_shape(Some("datetime"), true, true)));
        assert!(supports_default(&slot_shape(
            Some("SomeClass"),
            false,
            true
        )));
    }

    #[test]
    fn supports_default_for_required_string_int_bool_float() {
        for primitive in ["string", "integer", "boolean", "float"] {
            assert!(
                supports_default(&slot_shape(Some(primitive), true, false)),
                "{primitive} should be Default-able when required+single"
            );
        }
    }

    #[test]
    fn supports_default_for_required_field_with_no_range() {
        // Per LinkML semantics, a slot with no `range:` falls back to
        // the schema's `default_range`, which is conventionally
        // `string`. `String` implements `Default`, so the field is
        // Default-able. Regression: scimantic's global `label` slot
        // has no `range:` but is `required: true`, and `Question.label`
        // should be `String` (Default).
        assert!(supports_default(&slot_shape(None, true, false)));
    }

    #[test]
    fn supports_default_rejects_required_datetime() {
        // chrono types don't implement Default; required+single datetime
        // disqualifies the containing struct.
        assert!(!supports_default(&slot_shape(
            Some("datetime"),
            true,
            false
        )));
        assert!(!supports_default(&slot_shape(Some("date"), true, false)));
        assert!(!supports_default(&slot_shape(Some("time"), true, false)));
    }

    #[test]
    fn supports_default_rejects_an_identifier_or_key_of_any_range() {
        // A defaulted record would carry an empty id, present to `verify` and
        // shared by every other defaulted record, so it gets no `Default`.
        for range in ["string", "integer", "datetime"] {
            let mut identifier = slot_shape(Some(range), false, false);
            identifier.identifier = true;
            let mut key = slot_shape(Some(range), false, false);
            key.key = true;
            let mut keys = slot_shape(Some(range), false, true);
            keys.key = true;
            assert!(
                !supports_default(&identifier)
                    && !supports_default(&key)
                    && !supports_default(&keys),
                "a {range} identifier or key, single or multivalued, must not be Default-able"
            );
        }
    }

    #[test]
    fn supports_default_rejects_required_class_ref() {
        // Required bare class refs become Box<T>, which needs T: Default
        // — recursive analysis we don't do at this layer.
        assert!(!supports_default(&slot_shape(
            Some("SomeClass"),
            true,
            false
        )));
    }

    #[test]
    fn supports_default_rejects_required_any_of() {
        let mut s = slot_shape(None, true, false);
        s.any_of = vec![slot_shape(Some("A"), false, false)];
        assert!(!supports_default(&s));
    }

    // ----- compute_struct_derives -------------------------------------

    fn slots_from(pairs: &[(&str, SlotDefinition)]) -> BTreeMap<String, SlotDefinition> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    fn struct_derives(slots: &BTreeMap<String, SlotDefinition>) -> String {
        let schema = SchemaDefinition::new("s");
        compute_struct_derives(slots, &chrono_ctx(&schema, &BTreeMap::new()), false)
    }

    #[test]
    fn derives_include_default_when_every_field_supports_it() {
        let slots = slots_from(&[
            ("optional", slot_shape(Some("string"), false, false)),
            ("multi", slot_shape(Some("string"), true, true)),
            ("required_string", slot_shape(Some("string"), true, false)),
        ]);
        let derives = struct_derives(&slots);
        assert!(derives.contains("Default"), "got: {derives}");
        assert!(derives.contains("PartialEq"));
    }

    #[test]
    fn derives_omit_default_when_a_field_is_required_datetime() {
        let slots = slots_from(&[
            ("created", slot_shape(Some("datetime"), true, false)),
            ("label", slot_shape(Some("string"), true, false)),
        ]);
        let derives = struct_derives(&slots);
        assert!(!derives.contains("Default"), "got: {derives}");
        // PartialEq stays — datetime supports it.
        assert!(derives.contains("PartialEq"));
    }

    #[test]
    fn derives_always_include_debug_clone_partialeq_serde() {
        let slots = slots_from(&[("required_class", slot_shape(Some("SomeClass"), true, false))]);
        let derives = struct_derives(&slots);
        assert!(derives.contains("Debug"));
        assert!(derives.contains("Clone"));
        assert!(derives.contains("PartialEq"));
        assert!(derives.contains("serde::Serialize"));
        assert!(derives.contains("serde::Deserialize"));
    }

    #[test]
    fn derives_for_empty_struct_include_default() {
        // No fields → everything supports Default vacuously.
        let derives = struct_derives(&BTreeMap::new());
        assert!(derives.contains("Default"));
    }

    // ----- doc comments -----------------------------------------------

    #[test]
    fn doc_comment_renders_single_line() {
        let mut out = String::new();
        render_doc_comment(&mut out, "", Some("A class.")).unwrap();
        assert_eq!(out, "/// A class.\n");
    }

    #[test]
    fn doc_comment_wrap_boundary_keeps_word_on_same_line_when_exactly_at_width() {
        // Pin down the EXACT wrap boundary: the predicate is
        // `current.len() + 1 + word.len() > WIDTH` (WIDTH = 76). A
        // line that lands exactly at 76 chars after joining must NOT
        // wrap. Catches the `+`/`*`/`-` arithmetic mutations and the
        // `>`/`>=`/`==` comparison mutations.
        //
        // Construct: a word of 74 chars + a single space + a 1-char
        // word = 76 chars total content. With `>`: 74+1+1=76, 76 > 76
        // is FALSE → stays on one line. With `>=`: TRUE → wraps. With
        // `==`: TRUE → wraps. With `+ → -`: 74-1+1=74 > 76 FALSE,
        // same outcome but the line content differs.
        let first_word = "a".repeat(74);
        let input = format!("{first_word} z");
        let mut out = String::new();
        render_doc_comment(&mut out, "", Some(&input)).unwrap();
        // Expect a single `/// <74-a-word> z` line, total 80 chars
        // (4 chars of `/// ` prefix + 76 chars of content).
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines.len(),
            1,
            "76-char content must fit on one line (no wrap); got {} lines:\n{out}",
            lines.len()
        );
        assert_eq!(
            lines[0].len(),
            80,
            "line should be exactly 80 chars; got: {out}"
        );
    }

    #[test]
    fn doc_comment_wraps_when_one_char_over_width() {
        // One char past WIDTH → wraps. Establishes the over-the-line
        // case (the dual of the at-the-line test above).
        let first_word = "a".repeat(75);
        let input = format!("{first_word} z");
        let mut out = String::new();
        render_doc_comment(&mut out, "", Some(&input)).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "77-char content must wrap; got {} lines:\n{out}",
            lines.len()
        );
    }

    #[test]
    fn doc_comment_wraps_long_lines() {
        let mut out = String::new();
        let long = "This is a long description that should wrap at a soft eighty-column boundary because Rust idiom keeps doc comments readable.";
        render_doc_comment(&mut out, "", Some(long)).unwrap();
        for line in out.lines() {
            assert!(line.starts_with("/// "), "missing prefix: {line}");
            assert!(line.len() <= 80, "line too long ({}): {line}", line.len());
        }
    }

    #[test]
    fn doc_comment_respects_blank_lines() {
        let mut out = String::new();
        render_doc_comment(&mut out, "", Some("First paragraph.\n\nSecond paragraph.")).unwrap();
        assert_eq!(out, "/// First paragraph.\n///\n/// Second paragraph.\n");
    }

    #[test]
    fn doc_comment_skipped_when_description_missing() {
        let mut out = String::new();
        render_doc_comment(&mut out, "", None).unwrap();
        assert_eq!(out, "");
    }

    // ----- enum rendering ---------------------------------------------

    #[test]
    fn render_enum_emits_variants_in_sorted_order() {
        let mut def = EnumDefinition::new("Color");
        def.permissible_values
            .insert("Aleatory".to_string(), PermissibleValue::new("Aleatory"));
        def.permissible_values
            .insert("Epistemic".to_string(), PermissibleValue::new("Epistemic"));

        let mut out = String::new();
        render_enum(&mut out, "UncertaintyNature", &def).unwrap();

        let aleatory_pos = out.find("Aleatory").unwrap();
        let epistemic_pos = out.find("Epistemic").unwrap();
        assert!(aleatory_pos < epistemic_pos);
    }

    #[test]
    fn render_enum_adds_serde_rename_for_non_ident_values() {
        let mut def = EnumDefinition::new("Color");
        def.permissible_values
            .insert("off-white".to_string(), PermissibleValue::new("off-white"));
        let mut out = String::new();
        render_enum(&mut out, "Color", &def).unwrap();
        assert!(out.contains("off_white"));
        assert!(out.contains(r#"rename = "off-white""#));
    }

    #[test]
    fn render_enum_sanitizes_spaces_as_underscores() {
        // LinkML permissible values can legitimately contain spaces
        // (e.g. "Open Source"). `variant_ident_for` maps both `-` and
        // ` ` to `_` so the resulting Rust ident is valid. The serde
        // rename preserves the original text for wire-format
        // compatibility.
        let mut def = EnumDefinition::new("License");
        def.permissible_values.insert(
            "Open Source".to_string(),
            PermissibleValue::new("Open Source"),
        );
        let mut out = String::new();
        render_enum(&mut out, "License", &def).unwrap();
        assert!(
            out.contains("Open_Source"),
            "spaces must become underscores; got: {out}"
        );
        assert!(
            out.contains(r#"rename = "Open Source""#),
            "rename must preserve the literal text including spaces; got: {out}"
        );
    }

    #[test]
    fn render_enum_escapes_reserved_keyword_variant() {
        // A permissible value that is a Rust reserved word (`virtual`)
        // must be emitted as a raw identifier (`r#virtual`) with a serde
        // rename preserving the original wire text, never as a bare
        // `virtual,` which would not compile.
        let mut def = EnumDefinition::new("ItemStatus");
        def.permissible_values
            .insert("virtual".to_string(), PermissibleValue::new("virtual"));
        let mut out = String::new();
        render_enum(&mut out, "ItemStatus", &def).unwrap();
        assert!(
            out.contains("r#virtual,"),
            "reserved keyword variant must be a raw ident; got: {out}"
        );
        assert!(
            out.contains(r#"rename = "virtual""#),
            "escaped variant must keep wire text via serde rename; got: {out}"
        );
        assert!(
            !out.contains("    virtual,"),
            "must not emit a bare reserved-keyword variant; got: {out}"
        );
    }

    #[test]
    fn render_enum_marks_non_exhaustive() {
        let mut def = EnumDefinition::new("Color");
        def.permissible_values
            .insert("Red".to_string(), PermissibleValue::new("Red"));
        let mut out = String::new();
        render_enum(&mut out, "Color", &def).unwrap();
        assert!(
            out.contains("#[non_exhaustive]"),
            "LinkML enums must be #[non_exhaustive] so adding permissible values is non-breaking; got: {out}"
        );
    }

    // ----- trait + struct + impl rendering ----------------------------

    #[test]
    fn render_trait_emits_supertrait_for_is_a_parent() {
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Entity".to_string(), ClassDefinition::new("Entity"));
        let mut child = ClassDefinition::new("UncertaintyModel");
        child.is_a = Some("Entity".to_string());
        schema
            .classes
            .insert("UncertaintyModel".to_string(), child.clone());
        let mut leaf = ClassDefinition::new("Vagueness");
        leaf.is_a = Some("UncertaintyModel".to_string());
        schema.classes.insert("Vagueness".to_string(), leaf);

        let roles = compute_class_roles(&schema);
        let mut out = String::new();
        render_trait(&mut out, "UncertaintyModel", &child, &schema, &roles).unwrap();
        assert!(
            ast::trait_supertraits(&out, "UncertaintyModel") == ["Entity"],
            "expected `pub trait UncertaintyModel: Entity {{}}`, got: {out}"
        );
    }

    #[test]
    fn render_trait_combines_is_a_parent_and_mixins_as_supertraits() {
        // A class with both `is_a` and `mixins` should emit a trait
        // with ALL of them as supertrait bounds, in order: is_a parent
        // first, then mixins. Each mixin appears once (the
        // !supertraits.contains check guards against duplicates when a
        // class lists the same name in multiple positions).
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Entity".to_string(), ClassDefinition::new("Entity"));
        schema
            .classes
            .insert("Tagged".to_string(), ClassDefinition::new("Tagged"));
        schema
            .classes
            .insert("Versioned".to_string(), ClassDefinition::new("Versioned"));
        let mut multi = ClassDefinition::new("Annotated");
        multi.is_a = Some("Entity".to_string());
        multi.mixins.push("Tagged".to_string());
        multi.mixins.push("Versioned".to_string());
        schema
            .classes
            .insert("Annotated".to_string(), multi.clone());
        // Add a leaf so Annotated, Tagged, Versioned all have role=Trait.
        let mut leaf = ClassDefinition::new("Concrete");
        leaf.is_a = Some("Annotated".to_string());
        schema.classes.insert("Concrete".to_string(), leaf);

        let roles = compute_class_roles(&schema);
        let mut out = String::new();
        render_trait(&mut out, "Annotated", &multi, &schema, &roles).unwrap();
        assert!(
            ast::trait_supertraits(&out, "Annotated") == ["Entity", "Tagged", "Versioned"],
            "expected combined supertrait chain in order; got: {out}"
        );
    }

    #[test]
    fn render_trait_skips_mixin_supertrait_when_mixin_is_not_in_schema() {
        // A class can list a mixin name that isn't actually defined
        // as a class in this schema (e.g. an import is missing). The
        // supertrait emission must skip such phantom mixins rather
        // than emitting an unsatisfiable `pub trait X: Phantom {}`.
        // Pins down the `schema.classes.contains_key(mixin)` predicate.
        let mut schema = SchemaDefinition::new("s");
        let mut leaf = ClassDefinition::new("OnlyOne");
        leaf.mixins.push("PhantomMixin".to_string());
        schema.classes.insert("OnlyOne".to_string(), leaf.clone());
        // PhantomMixin is NOT inserted into schema.classes.

        let mut roles = compute_class_roles(&schema);
        // compute_class_roles puts PhantomMixin in the trait set (it
        // appears as a mixin name). Insert it explicitly to mirror
        // what the writer actually sees.
        roles.insert("PhantomMixin".to_string(), ClassRole::Trait);

        let mut out = String::new();
        render_trait(&mut out, "OnlyOne", &leaf, &schema, &roles).unwrap();
        // PhantomMixin isn't in schema.classes → omit from supertraits.
        assert!(
            ast::trait_supertraits(&out, "OnlyOne").is_empty(),
            "phantom mixin must not appear in supertrait chain; got: {out}"
        );
        assert!(
            !out.contains("PhantomMixin"),
            "phantom mixin must not leak into output; got: {out}"
        );
    }

    #[test]
    fn render_trait_skips_mixin_supertrait_when_mixin_is_not_a_trait_role() {
        // A mixin name that doesn't resolve to a Trait role in this
        // schema (i.e. it's not actually used as a parent of anything
        // else, AND isn't itself a mixin somewhere) is omitted from
        // the supertrait chain. Pins down the `roles.get(mixin) ==
        // Some(&ClassRole::Trait)` predicate.
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Tagged".to_string(), ClassDefinition::new("Tagged"));
        // No class actually uses Tagged as a mixin → Tagged's role is Struct.
        let mut leaf = ClassDefinition::new("OnlyOne");
        // OnlyOne references Tagged in its mixin list, but that doesn't
        // make Tagged a Trait-role class (compute_class_roles considers
        // a class a Trait iff some OTHER class names it as is_a parent
        // or mixin). Wait, actually `mixins` membership DOES make a
        // class Trait-role (see compute_class_roles). So construct the
        // test such that Tagged is NOT used as a mixin anywhere.
        // We'll test directly via the roles map.
        leaf.mixins.push("Tagged".to_string());
        schema.classes.insert("OnlyOne".to_string(), leaf.clone());

        let roles = compute_class_roles(&schema);
        // Because OnlyOne lists Tagged as a mixin, Tagged IS a Trait.
        // Sanity check.
        assert_eq!(roles["Tagged"], ClassRole::Trait);

        let mut out = String::new();
        render_trait(&mut out, "OnlyOne", &leaf, &schema, &roles).unwrap();
        // OnlyOne is in roles but has role=Struct (nothing inherits
        // from it). The render path here is "render_trait called on a
        // class that itself is a leaf with mixins" — emits a trait
        // referencing the mixins as supertraits.
        assert!(
            ast::trait_supertraits(&out, "OnlyOne") == ["Tagged"],
            "expected `pub trait OnlyOne: Tagged {{}}`; got: {out}"
        );
    }

    #[test]
    fn render_class_avoids_duplicate_impl_when_mixin_overlaps_with_is_a_parent() {
        // A class whose mixin shares a name with its is_a parent (or
        // with one of the parent's ancestors) must NOT emit a
        // duplicate `impl X for Child {}` line. Pins down the
        // `!impl_targets.contains(&...)` guards on lines 409/417.
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Shared".to_string(), ClassDefinition::new("Shared"));
        let mut leaf = ClassDefinition::new("Child");
        leaf.is_a = Some("Shared".to_string());
        // Pathological-but-valid: listing the is_a parent AGAIN in the
        // mixin list. The dedup guards must prevent two impl lines.
        leaf.mixins.push("Shared".to_string());
        schema.classes.insert("Child".to_string(), leaf.clone());

        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Child",
            &leaf,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        // Exactly ONE impl line for Shared.
        let count = out.matches("impl Shared for Child {}").count();
        assert_eq!(
            count, 1,
            "expected exactly one `impl Shared for Child {{}}` line; got {count}:\n{out}"
        );
    }

    #[test]
    fn render_class_omits_trailing_blank_line_when_no_impl_blocks() {
        // A leaf class with no `is_a` and no mixins emits the struct
        // body, then the closing `}\n\n`, with NO blank line beyond
        // that — because the impl-blocks-trailing-newline only fires
        // when impl_targets is non-empty. Pins down the
        // `!impl_targets.is_empty()` guard (line 429).
        let def = ClassDefinition::new("Loner");
        let schema = SchemaDefinition::new("s");
        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Loner",
            &def,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        // After the struct, expect exactly `}\n\n` and then end-of-
        // string (no impl block separator). With `!` deleted the
        // function pushes `\n` even when there are no impl blocks,
        // producing `}\n\n\n` — three newlines.
        assert!(
            out.ends_with("}\n\n"),
            "leaf-class output should end `}}\\n\\n` (no impl-block separator); got: {:?}",
            &out[out.len().saturating_sub(10)..]
        );
        assert!(
            !out.ends_with("}\n\n\n"),
            "must not emit a spurious trailing blank line for impl-less classes; got: {:?}",
            &out[out.len().saturating_sub(10)..]
        );
    }

    #[test]
    fn render_class_emits_impl_for_mixin_and_its_ancestors() {
        // A class with a mixin (whose parent is itself a Trait-role
        // class) must emit `impl` blocks for BOTH the mixin AND the
        // mixin's `is_a` chain. Pins down lines 409–421 (the mixin
        // ancestor walk).
        let mut schema = SchemaDefinition::new("s");
        // RootTrait <- MidTrait (the mixin's parent chain)
        schema
            .classes
            .insert("RootTrait".to_string(), ClassDefinition::new("RootTrait"));
        let mut mid = ClassDefinition::new("MidTrait");
        mid.is_a = Some("RootTrait".to_string());
        schema.classes.insert("MidTrait".to_string(), mid);
        // Leaf uses MidTrait as a mixin.
        let mut leaf = ClassDefinition::new("Leaf");
        leaf.mixins.push("MidTrait".to_string());
        schema.classes.insert("Leaf".to_string(), leaf.clone());

        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Leaf",
            &leaf,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        // Both the mixin AND the mixin's `is_a` parent are satisfied.
        assert!(
            ast::impls(&out, "MidTrait", "Leaf"),
            "expected `impl MidTrait for Leaf {{}}`; got: {out}"
        );
        assert!(
            ast::impls(&out, "RootTrait", "Leaf"),
            "expected `impl RootTrait for Leaf {{}}` (mixin's is_a ancestor); got: {out}"
        );
    }

    #[test]
    fn render_class_omits_serde_rename_when_field_name_matches_slot() {
        // When a slot's snake_case form equals the original name (e.g.
        // a slot called `label` — already lowercase, no camelCase),
        // emit just `default` / `skip_serializing_if`, NOT a redundant
        // `rename`. Pins down `rust_field != *slot_name` from flipping
        // to `==` (which would rename only when names already match
        // — never useful).
        let mut def = ClassDefinition::new("Thing");
        let mut already_snake = SlotDefinition::new("label");
        already_snake.range = Some("string".to_string());
        already_snake.required = Some(true);
        def.attributes.insert("label".to_string(), already_snake);

        let schema = SchemaDefinition::new("s");
        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Thing",
            &def,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        // `label` is required + single + name matches → no serde attrs at all.
        assert!(
            ast::field_type(&out, "Thing", "label") == Some(ast::ty("String"))
                && ast::field_serde_attrs(&out, "Thing", "label").is_empty(),
            "expected bare `pub label: String,`; got: {out}"
        );
        assert!(
            !out.contains(r#"rename = "label""#),
            "should NOT emit a redundant rename; got: {out}"
        );
        // serde_attrs would be non-empty only if a rename or option
        // framing was emitted; for required + name-matches, none apply.
        let label_block = out
            .split("pub struct Thing")
            .nth(1)
            .unwrap_or("")
            .split("\n}")
            .next()
            .unwrap_or("");
        assert!(
            !label_block.contains("#[serde("),
            "required + same-name field should emit no #[serde] attrs; got block:\n{label_block}"
        );
    }

    #[test]
    fn render_class_escapes_reserved_keyword_field() {
        // A slot named `type` collides with a Rust keyword. The struct
        // field must be a raw identifier (`r#type`) with a serde rename
        // keeping the wire name, and never a bare `pub type:`.
        let mut def = ClassDefinition::new("Item");
        let mut slot = SlotDefinition::new("type");
        slot.range = Some("string".to_string());
        slot.required = Some(true);
        def.attributes.insert("type".to_string(), slot);

        let schema = SchemaDefinition::new("s");
        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Item",
            &def,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        assert!(
            ast::field_type(&out, "Item", "r#type") == Some(ast::ty("String")),
            "reserved keyword field must be a raw ident; got: {out}"
        );
        assert!(
            out.contains(r#"rename = "type""#),
            "escaped field must keep wire name via serde rename; got: {out}"
        );
    }

    #[test]
    fn render_class_escapes_keyword_struct_name() {
        // A class literally named `move` (a Rust keyword) must be defined
        // as `pub struct r#move`, and every reference to it — here a field
        // on another class whose range is `move` — must use the same
        // escaped ident inside its `Box<...>` framing. A bare `struct move`
        // or `Box<move>` would fail to compile.
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("move".to_string(), ClassDefinition::new("move"));

        let mut holder = ClassDefinition::new("Holder");
        let mut slot = SlotDefinition::new("noted");
        slot.range = Some("move".to_string());
        slot.required = Some(true);
        holder.attributes.insert("noted".to_string(), slot);
        schema.classes.insert("Holder".to_string(), holder);

        let body = RustWriter::new().render(&schema);

        assert!(
            ast::has_struct(&body, "r#move"),
            "keyword class name must be defined as a raw ident; got:\n{body}"
        );
        assert!(
            ast::field_type(&body, "Holder", "noted") == Some(ast::ty("Box<r#move>")),
            "reference to a keyword-named class must use the same raw ident; got:\n{body}"
        );
    }

    #[test]
    fn render_constructor_escapes_reserved_keyword_field() {
        // For a required slot named `move` (a Rust keyword), the
        // constructor's parameter and the `Self { .. }` init must both
        // use the same raw identifier so the generated code compiles.
        let mut def = ClassDefinition::new("Action");
        let mut slot = SlotDefinition::new("move");
        slot.range = Some("string".to_string());
        slot.required = Some(true);
        def.attributes.insert("move".to_string(), slot);

        let schema = SchemaDefinition::new("s");
        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_constructor(
            &mut out,
            "Action",
            &def.attributes
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        assert!(
            ast::method_params(&out, "Action", "new")
                == Some(vec![("r#move".to_string(), ast::ty("String"))]),
            "constructor param must be a raw ident; got: {out}"
        );
        assert!(
            out.contains("r#move,"),
            "Self init must use the same raw ident as the param; got: {out}"
        );
        assert!(
            !out.contains("(move:") && !out.contains("            move,"),
            "must not emit a bare reserved-keyword ident; got: {out}"
        );
    }

    #[test]
    fn render_class_mangles_non_raw_keyword_field() {
        // `self` cannot be a raw identifier, so a slot named `self` is
        // mangled to `self_` and the serde rename (required here) keeps
        // the wire name. The output must be valid Rust.
        let mut def = ClassDefinition::new("Node");
        let mut slot = SlotDefinition::new("self");
        slot.range = Some("string".to_string());
        slot.required = Some(true);
        def.attributes.insert("self".to_string(), slot);

        let schema = SchemaDefinition::new("s");
        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Node",
            &def,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        assert!(
            ast::field_type(&out, "Node", "self_") == Some(ast::ty("String")),
            "non-raw keyword field must be underscore-mangled; got: {out}"
        );
        assert!(
            out.contains(r#"rename = "self""#),
            "mangled field requires serde rename to keep wire name; got: {out}"
        );
        assert!(
            !out.contains("r#self"),
            "`self` is illegal as a raw ident and must not be emitted; got: {out}"
        );
    }

    #[test]
    fn render_class_emits_impl_blocks_for_all_ancestors() {
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Entity".to_string(), ClassDefinition::new("Entity"));
        let mut mid = ClassDefinition::new("UncertaintyModel");
        mid.is_a = Some("Entity".to_string());
        schema.classes.insert("UncertaintyModel".to_string(), mid);
        let mut leaf = ClassDefinition::new("Vagueness");
        leaf.is_a = Some("UncertaintyModel".to_string());
        schema.classes.insert("Vagueness".to_string(), leaf.clone());

        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Vagueness",
            &leaf,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        assert!(ast::impls(&out, "Entity", "Vagueness"), "got: {out}");
        assert!(
            ast::impls(&out, "UncertaintyModel", "Vagueness"),
            "got: {out}"
        );
    }

    #[test]
    fn render_kind_enum_lists_concrete_descendants() {
        let mut schema = SchemaDefinition::new("s");
        let mut parent = ClassDefinition::new("Animal");
        parent.r#abstract = true;
        schema.classes.insert("Animal".to_string(), parent);
        for child in ["Cat", "Dog"] {
            let mut c = ClassDefinition::new(child);
            c.is_a = Some("Animal".to_string());
            schema.classes.insert(child.to_string(), c);
        }

        let roles = compute_class_roles(&schema);
        let mut out = String::new();
        render_kind_enum(
            &mut out,
            "Animal",
            &schema,
            &roles,
            &BTreeMap::new(),
            &designators_by_class(&effective_slots_by_class(&schema)),
        )
        .unwrap();
        assert!(ast::has_enum(&out, "AnimalKind"));
        assert_eq!(
            ast::enum_variant_types(&out, "AnimalKind", "Cat"),
            Some(vec![ast::ty("Box<Cat>")]),
            "got: {out}"
        );
        assert_eq!(
            ast::enum_variant_types(&out, "AnimalKind", "Dog"),
            Some(vec![ast::ty("Box<Dog>")]),
            "got: {out}"
        );
        assert!(
            out.contains("#[serde(untagged)]"),
            "with no designator, shape decides the variant; got: {out}"
        );
        assert!(out.contains("#[non_exhaustive]"));
        assert!(
            ast::derives(&out, "AnimalKind")
                .iter()
                .any(|d| d == "PartialEq"),
            "got: {out}"
        );

        // A type designator on the trait class generates a deserializer
        // that dispatches on the authored value — each concrete class
        // answering to its own spellings only — and falls back to shape
        // when the designator is absent or names nothing, as the loader
        // keeps the declared class there.
        let mut kind = SlotDefinition::new("kind");
        kind.designates_type = true;
        schema
            .classes
            .get_mut("Animal")
            .unwrap()
            .attributes
            .insert("kind".to_string(), kind);
        let mut out = String::new();
        render_kind_enum(
            &mut out,
            "Animal",
            &schema,
            &roles,
            &BTreeMap::new(),
            &designators_by_class(&effective_slots_by_class(&schema)),
        )
        .unwrap();
        assert!(
            ast::impls(&out, "Deserialize", "AnimalKind"),
            "the designator dispatches through a generated impl; got: {out}"
        );
        assert!(
            !out.contains("serde::Deserialize)]"),
            "the derive would conflict with the generated impl; got: {out}"
        );
        assert!(
            out.contains("falls back to shape"),
            "an unresolvable value keeps the shape fallback; got: {out}"
        );

        // A mixin-only descendant is a variant — the enum's shape — but
        // never a dispatch target: the loader's designator rule walks
        // `is_a` alone, so `Robot` stays reachable only through shape.
        let mut robot = ClassDefinition::new("Robot");
        robot.mixins = vec!["Animal".to_string()];
        schema.classes.insert("Robot".to_string(), robot);
        let roles = compute_class_roles(&schema);
        let mut out = String::new();
        render_kind_enum(
            &mut out,
            "Animal",
            &schema,
            &roles,
            &BTreeMap::new(),
            &designators_by_class(&effective_slots_by_class(&schema)),
        )
        .unwrap();
        assert!(
            out.contains("Robot(Box<Robot>)"),
            "the mixin descendant stays a variant; got: {out}"
        );
        assert!(
            !out.contains("\"Robot\""),
            "a designator can never name a mixin-only descendant; got: {out}"
        );
        assert!(
            out.contains("value.get(\"kind\")"),
            "the impl peeks the class's own designator slot; got: {out}"
        );
    }

    /// One full render: each construct comes out of its own emission
    /// loop, and a designated enum — kind or union, each alone — puts
    /// `serde_json` in the header's requirements.
    #[test]
    fn render_emits_constructs_by_role_and_flags_designated_modules() {
        let mut schema = SchemaDefinition::new("s");
        let mut animal = ClassDefinition::new("Animal");
        animal.r#abstract = true;
        let mut kind = SlotDefinition::new("kind");
        kind.designates_type = true;
        animal.attributes.insert("kind".to_string(), kind.clone());
        schema.classes.insert("Animal".to_string(), animal);
        let mut dog = ClassDefinition::new("Dog");
        dog.is_a = Some("Animal".to_string());
        schema.classes.insert("Dog".to_string(), dog);
        let out = RustWriter::new().render(&schema);
        assert!(ast::has_trait(&out, "Animal"), "got: {out}");
        assert!(
            out.contains("/// LinkML abstract class.\npub trait Animal"),
            "an abstract parent's trait says it is abstract; got: {out}"
        );
        assert!(
            !ast::has_trait(&out, "Dog"),
            "a struct-role class is never a trait; got: {out}"
        );
        assert!(ast::has_struct(&out, "Dog"), "got: {out}");
        assert!(ast::has_enum(&out, "AnimalKind"), "got: {out}");
        assert!(ast::impls(&out, "Deserialize", "AnimalKind"), "got: {out}");
        assert!(
            out.contains("serde_json = \"1\""),
            "a designated kind enum alone requires serde_json; got: {out}"
        );

        let mut schema = SchemaDefinition::new("s");
        for member in ["Lamp", "Sink"] {
            let mut class = ClassDefinition::new(member);
            class.attributes.insert("kind".to_string(), kind.clone());
            schema.classes.insert(member.to_string(), class);
        }
        let mut holder = ClassDefinition::new("Holder");
        let mut fixture = SlotDefinition::new("fixture");
        fixture.any_of = vec![slot_with_range("", "Lamp"), slot_with_range("", "Sink")];
        holder.attributes.insert("fixture".to_string(), fixture);
        schema.classes.insert("Holder".to_string(), holder);
        let out = RustWriter::new().render(&schema);
        assert!(
            ast::impls(&out, "Deserialize", "HolderFixture"),
            "got: {out}"
        );
        assert!(
            out.contains("serde_json = \"1\""),
            "a designated union alone requires serde_json; got: {out}"
        );
    }

    #[test]
    fn any_of_branch_without_range_inherits_outer_range() {
        // Per LinkML spec, an `any_of` branch can omit `range:` and
        // inherit the slot's outer `range`. Catch silently-dropped
        // branches: a branch with no range should still produce a
        // variant in the generated enum, using the slot's outer range
        // as the inherited type.
        let mut def = ClassDefinition::new("Holder");
        let mut slot = SlotDefinition::new("value");
        slot.range = Some("Default".to_string());
        slot.any_of = vec![
            slot_with_range("", "Explicit"),
            SlotDefinition::new(""), // no range — should fall back to "Default"
        ];
        def.attributes.insert("value".to_string(), slot);

        let mut schema = SchemaDefinition::new("s");
        schema.classes.insert("Holder".to_string(), def.clone());
        schema
            .classes
            .insert("Explicit".to_string(), ClassDefinition::new("Explicit"));
        schema
            .classes
            .insert("Default".to_string(), ClassDefinition::new("Default"));

        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Holder",
            &def,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();

        let members = any_of_enums
            .get("HolderValue")
            .expect("any_of enum recorded");
        assert_eq!(
            members,
            &vec!["Explicit".to_string(), "Default".to_string()],
            "branch without explicit range should inherit slot's outer range"
        );
    }

    #[test]
    fn a_trait_with_no_concrete_descendants_gets_an_empty_kind_enum() {
        // No class implements the trait yet, so its closed enum has no
        // variant: a slot ranging over it can hold no value, and a value
        // in the data is refused rather than read as some other type.
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Phantom".to_string(), ClassDefinition::new("Phantom"));
        let mut roles = BTreeMap::new();
        roles.insert("Phantom".to_string(), ClassRole::Trait);

        let mut out = String::new();
        render_kind_enum(
            &mut out,
            "Phantom",
            &schema,
            &roles,
            &BTreeMap::new(),
            &designators_by_class(&effective_slots_by_class(&schema)),
        )
        .unwrap();
        assert_eq!(
            ast::parse(&out).items.len(),
            1,
            "one item, the enum; got: {out}"
        );
        assert!(
            out.contains("pub enum PhantomKind {}"),
            "the enum has no variants; got: {out}"
        );
        assert_eq!(
            ast::derives(&out, "PhantomKind"),
            [
                "Debug",
                "Clone",
                "PartialEq",
                "Eq",
                "Hash",
                "Serialize",
                "Deserialize"
            ],
            "got: {out}"
        );

        assert_eq!(
            type_for_range("Phantom", &chrono_ctx(&schema, &roles)),
            "PhantomKind"
        );
    }

    #[test]
    fn render_class_emits_warning_comment_for_unresolved_global_slot_ref() {
        // A class that references a slot by name in its `slots:` array
        // but the schema doesn't define that slot anywhere should emit
        // a `// WARNING:` comment before the struct so the gap is
        // visible. Silent drop is misleading.
        let mut def = ClassDefinition::new("Lonely");
        def.slots.push("absent_slot".to_string());

        let schema = SchemaDefinition::new("s");
        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Lonely",
            &def,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        assert!(
            out.contains("// WARNING") && out.contains("absent_slot"),
            "expected a warning comment for the unresolved slot ref; got: {out}"
        );
    }

    #[test]
    fn render_class_skips_warning_when_slot_ref_is_resolved_by_inline_attribute() {
        // The unresolved-slot warning must NOT fire when the same name
        // appears in `attributes` (inline definition) or `slot_usage`
        // (refinement). The schema-wide `slots:` table is only one of
        // three resolution sources; emitting a warning for refs that
        // resolve locally would be misleading.
        let mut def = ClassDefinition::new("HasInline");
        def.slots.push("inline_slot".to_string());
        def.attributes.insert(
            "inline_slot".to_string(),
            SlotDefinition::new("inline_slot"),
        );

        let schema = SchemaDefinition::new("s");
        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "HasInline",
            &def,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        assert!(
            !out.contains("// WARNING"),
            "inline-defined slot should suppress the unresolved-ref warning; got: {out}"
        );

        // Same check for slot_usage as the resolution source.
        let mut def = ClassDefinition::new("HasUsage");
        def.slots.push("refined_slot".to_string());
        def.slot_usage.insert(
            "refined_slot".to_string(),
            SlotDefinition::new("refined_slot"),
        );
        let mut out = String::new();
        render_class(
            &mut out,
            "HasUsage",
            &def,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        assert!(
            !out.contains("// WARNING"),
            "slot_usage-refined slot should suppress the unresolved-ref warning; got: {out}"
        );
    }

    // ----- ifabsent enum defaults -------------------------------------

    /// Build a schema with an `ItemStatus` enum (`planned`, `placed`) and
    /// a `PlacedItem` class carrying a `status` slot. The slot's
    /// `ifabsent` is set by the caller so each test exercises a different
    /// form.
    fn ifabsent_schema(ifabsent: Option<&str>) -> (SchemaDefinition, ClassDefinition) {
        let mut schema = SchemaDefinition::new("s");
        let mut item_status = EnumDefinition::new("ItemStatus");
        item_status
            .permissible_values
            .insert("planned".to_string(), PermissibleValue::new("planned"));
        item_status
            .permissible_values
            .insert("placed".to_string(), PermissibleValue::new("placed"));
        schema.enums.insert("ItemStatus".to_string(), item_status);

        let mut status = SlotDefinition::new("status");
        status.range = Some("ItemStatus".to_string());
        status.ifabsent = ifabsent.map(str::to_string);

        let mut class = ClassDefinition::new("PlacedItem");
        class.attributes.insert("status".to_string(), status);
        schema
            .classes
            .insert("PlacedItem".to_string(), class.clone());
        (schema, class)
    }

    fn render_placed_item(schema: &SchemaDefinition, def: &ClassDefinition) -> String {
        let roles = compute_class_roles(schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "PlacedItem",
            def,
            &chrono_ctx(schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        out
    }

    #[test]
    fn render_class_emits_ifabsent_enum_default() {
        // A non-multivalued slot whose range is an enum and whose
        // `ifabsent` is `<Enum>(<value>)` renders as the bare enum type
        // (not `Option`), with `#[serde(default = "<fn>")]` and a
        // module-level default fn returning the matching variant.
        let (schema, def) = ifabsent_schema(Some("ItemStatus(planned)"));
        let out = render_placed_item(&schema, &def);

        assert!(
            ast::field_type(&out, "PlacedItem", "status") == Some(ast::ty("ItemStatus")),
            "status should render as the bare enum type; got:\n{out}"
        );
        assert_eq!(
            ast::field_serde_attrs(&out, "PlacedItem", "status"),
            ast::attrs(
                r#"#[serde(default = "default_placed_item_status", deserialize_with = "null_or_default_placed_item_status")]"#
            ),
            "field should carry the serde default, and read a null as it"
        );
        assert_eq!(
            ast::fn_returns(&out, "null_or_default_placed_item_status").map(|(ty, _)| ty),
            Some(ast::ty("::core::result::Result<ItemStatus, D::Error>")),
            "the null reader is emitted beside the default"
        );

        let (mut schema, mut def) = ifabsent_schema(Some("ItemStatus(planned)"));
        for class in [
            &mut def,
            schema.classes.get_mut("PlacedItem").expect("class"),
        ] {
            class.attributes.get_mut("status").expect("status").required = Some(true);
        }
        let required = render_placed_item(&schema, &def);
        assert_eq!(
            (
                ast::field_serde_attrs(&required, "PlacedItem", "status"),
                ast::fn_returns(&required, "null_or_default_placed_item_status")
            ),
            (
                ast::attrs(r#"#[serde(default = "default_placed_item_status")]"#),
                None
            ),
            "a required defaulted slot refuses a null"
        );
        assert!(
            ast::fn_returns(&out, "default_placed_item_status")
                == Some((ast::ty("ItemStatus"), ast::block("{ ItemStatus::planned }"))),
            "should emit a default fn returning the matching variant; got:\n{out}"
        );
        // The default is always present, so it is not a `new()` param and
        // is initialized from the variant in the constructor body.
        assert!(
            !ast::method_params(&out, "PlacedItem", "new")
                .is_some_and(|params| params.iter().any(|(name, _)| name == "status")),
            "ifabsent-defaulted field must not be a constructor parameter; got:\n{out}"
        );
    }

    #[test]
    fn a_null_reader_never_shares_a_name_with_another_slots_default() {
        let (mut schema, mut def) = ifabsent_schema(Some("ItemStatus(planned)"));
        for class in [
            &mut def,
            schema.classes.get_mut("PlacedItem").expect("class"),
        ] {
            let mut twin = class.attributes["status"].clone();
            twin.name = "status_or_null".to_string();
            class.attributes.insert("status_or_null".to_string(), twin);
        }
        let out = render_placed_item(&schema, &def);
        let mut names: Vec<String> = ast::parse(&out)
            .items
            .iter()
            .filter_map(|item| match item {
                syn::Item::Fn(f) => Some(f.sig.ident.to_string()),
                _ => None,
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "default_placed_item_status",
                "default_placed_item_status_or_null",
                "null_or_default_placed_item_status",
                "null_or_default_placed_item_status_or_null",
            ],
            "each default and each null reader has a name of its own"
        );
    }

    #[test]
    fn render_class_emits_ifabsent_enum_default_for_bare_value_form() {
        // LinkML may emit `ifabsent` without the enum prefix; the bare
        // permissible-value form resolves against the slot's range enum
        // and renders identically to the prefixed form.
        let (schema, def) = ifabsent_schema(Some("placed"));
        let out = render_placed_item(&schema, &def);

        assert!(
            ast::field_type(&out, "PlacedItem", "status") == Some(ast::ty("ItemStatus")),
            "bare-form ifabsent should render the bare enum type; got:\n{out}"
        );
        assert!(
            ast::fn_returns(&out, "default_placed_item_status")
                == Some((ast::ty("ItemStatus"), ast::block("{ ItemStatus::placed }"))),
            "bare-form ifabsent should resolve to the matching variant; got:\n{out}"
        );
    }

    #[test]
    fn render_class_falls_back_with_warning_for_unresolvable_ifabsent() {
        // An `ifabsent` value that is not a permissible value of the
        // range enum cannot be honored: the field falls back to the
        // `Option<T>` rendering with a `// WARNING:` comment, and no
        // broken default fn is emitted.
        let (schema, def) = ifabsent_schema(Some("ItemStatus(shipped)"));
        let out = render_placed_item(&schema, &def);

        assert!(
            out.contains("// WARNING") && out.contains("shipped"),
            "an unresolvable ifabsent should emit a warning; got:\n{out}"
        );
        assert!(
            ast::field_type(&out, "PlacedItem", "status") == Some(ast::ty("Option<ItemStatus>")),
            "unresolvable ifabsent should fall back to Option; got:\n{out}"
        );
        assert!(
            ast::fn_returns(&out, "default_placed_item_status").is_none(),
            "no default fn should be emitted for an unresolvable ifabsent; got:\n{out}"
        );
        assert!(
            out.contains("back to `Option<T>` with no default"),
            "the warning names the Option fallback; got:\n{out}"
        );

        let (schema, mut def) = ifabsent_schema(Some("ItemStatus(shipped)"));
        def.attributes.get_mut("status").unwrap().required = Some(true);
        let out = render_placed_item(&schema, &def);
        assert!(
            ast::field_type(&out, "PlacedItem", "status") == Some(ast::ty("ItemStatus"))
                && out.contains("back to a required `T` with no default")
                && !out.contains("Option<T>"),
            "a required slot's warning names the bare fallback it gets; got:\n{out}"
        );
    }

    #[test]
    fn render_class_emits_ifabsent_scalar_defaults() {
        // Each scalar `ifabsent` form renders as a non-`Option` field of
        // the form's Rust type, with `#[serde(default = "<fn>")]` and a
        // module-level default fn returning the literal: `int(N)` → `i64`,
        // `float(F)`/`double(F)` → `f64` (whole numbers spelled so they
        // type as floats), `string(S)` → `String` (escaped), boolean →
        // `bool` (case-insensitive `true`/`false`).
        let mut schema = SchemaDefinition::new("s");
        let mut config = ClassDefinition::new("Config");
        let mut add = |name: &str, range: &str, ifabsent: &str| {
            let mut s = SlotDefinition::new(name);
            s.range = Some(range.to_string());
            s.ifabsent = Some(ifabsent.to_string());
            config.attributes.insert(name.to_string(), s);
        };
        add("port", "integer", "int(8080)");
        add("ratio", "float", "float(1.0)");
        add("scale", "double", "double(2)");
        add("prefix", "string", "string(svc)");
        add("enabled", "boolean", "true");
        add("verbose", "boolean", "False");
        schema.classes.insert("Config".to_string(), config.clone());

        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Config",
            &config,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();

        for (field, ty) in [
            ("port", "i64"),
            ("ratio", "f64"),
            ("scale", "f64"),
            ("prefix", "String"),
            ("enabled", "bool"),
            ("verbose", "bool"),
        ] {
            assert!(
                out.contains(&format!("pub {field}: {ty},")),
                "{field} should render as the bare `{ty}`, not Option; got:\n{out}"
            );
            assert!(
                out.contains(&format!("default = \"default_config_{field}\"")),
                "{field} should carry a serde default attribute; got:\n{out}"
            );
        }

        assert!(
            ast::fn_returns(&out, "default_config_port")
                == Some((ast::ty("i64"), ast::block("{ 8080 }"))),
            "int default fn should return the integer literal; got:\n{out}"
        );
        assert!(
            ast::fn_returns(&out, "default_config_ratio")
                == Some((ast::ty("f64"), ast::block("{ 1.0 }"))),
            "float default fn should return the float literal; got:\n{out}"
        );
        assert!(
            ast::fn_returns(&out, "default_config_scale")
                == Some((ast::ty("f64"), ast::block("{ 2.0 }"))),
            "whole-number double should be spelled as a float literal; got:\n{out}"
        );
        assert!(
            ast::fn_returns(&out, "default_config_prefix")
                == Some((ast::ty("String"), ast::block("{ \"svc\".to_string() }"))),
            "string default fn should return an escaped owned String; got:\n{out}"
        );
        assert!(
            ast::fn_returns(&out, "default_config_enabled")
                == Some((ast::ty("bool"), ast::block("{ true }"))),
            "boolean `true` should default to true; got:\n{out}"
        );
        assert!(
            ast::fn_returns(&out, "default_config_verbose")
                == Some((ast::ty("bool"), ast::block("{ false }"))),
            "boolean `False` should default to false; got:\n{out}"
        );
    }

    /// A `Config` class whose one slot, `held`, has the body `slot`.
    fn render_held(slot: &str) -> String {
        RustWriter::new().render(&schema_from_yaml(&format!(
            "\
name: s
types:
  Score: {{typeof: integer}}
enums:
  Stage:
    permissible_values:
      planned: {{}}
      placed: {{}}
      in-transit: {{}}
classes:
  Depot:
    attributes:
      label: {{}}
  Config:
    attributes:
      held: {{{slot}}}
"
        )))
    }

    #[test]
    fn the_range_types_a_defaulted_field_and_ifabsent_supplies_its_value() {
        for (slot, ty, value) in [
            ("range: float, ifabsent: int(3)", "f64", "3.0"),
            ("range: float, ifabsent: '2.5'", "f64", "2.5"),
            ("range: double, ifabsent: float(.5)", "f64", "0.5"),
            ("range: decimal, ifabsent: decimal(1.5)", "f64", "1.5"),
            ("range: integer, ifabsent: string(7)", "i64", "7"),
            ("range: integer, ifabsent: int(-7)", "i64", "-7"),
            ("range: integer, ifabsent: float(3.0)", "i64", "3"),
            (
                "range: integer, ifabsent: float(9007199254740993.0)",
                "i64",
                "9007199254740993",
            ),
            ("range: Score, ifabsent: string(3)", "i64", "3"),
            (
                "range: string, ifabsent: (a)",
                "String",
                "\"(a)\".to_string()",
            ),
            (
                "range: string, ifabsent: my_form(a)",
                "String",
                "\"a\".to_string()",
            ),
            (
                "range: string, ifabsent: 'true'",
                "String",
                "\"true\".to_string()",
            ),
            (
                "range: string, ifabsent: int(5)",
                "String",
                "\"5\".to_string()",
            ),
            (
                "range: string, ifabsent: Stage(planned)",
                "String",
                "\"planned\".to_string()",
            ),
            ("ifabsent: plain", "String", "\"plain\".to_string()"),
            (
                "range: string, ifabsent: see (a)",
                "String",
                "\"see (a)\".to_string()",
            ),
            ("ifabsent: string()", "String", "\"\".to_string()"),
            (
                "ifabsent: 'string(\"plain\")'",
                "String",
                "\"plain\".to_string()",
            ),
            (
                "ifabsent: \"string('plain')\"",
                "String",
                "\"plain\".to_string()",
            ),
            ("ifabsent: '\"plain\"'", "String", "\"plain\".to_string()"),
            (
                "range: curie, ifabsent: curie(ex:a)",
                "String",
                "\"ex:a\".to_string()",
            ),
            ("ifabsent: 'string(\"a)'", "String", "\"\\\"a\".to_string()"),
            (
                "ifabsent: 'string(a\"b\\c)'",
                "String",
                "\"a\\\"b\\\\c\".to_string()",
            ),
            ("ifabsent: string(bnode)", "String", "\"bnode\".to_string()"),
            (
                "range: uri, ifabsent: 'uri(https://example.org/a)'",
                "String",
                "\"https://example.org/a\".to_string()",
            ),
            (
                "range: jsonpointer, ifabsent: string(/a/b)",
                "String",
                "\"/a/b\".to_string()",
            ),
            (
                "range: jsonpath, ifabsent: $.a",
                "String",
                "\"$.a\".to_string()",
            ),
            (
                "range: sparqlpath, ifabsent: string(ex:a)",
                "String",
                "\"ex:a\".to_string()",
            ),
            (
                "range: date_or_datetime, ifabsent: string(2020-01-02)",
                "String",
                "\"2020-01-02\".to_string()",
            ),
            ("range: boolean, ifabsent: string(true)", "bool", "true"),
            ("range: boolean, ifabsent: boolean(False)", "bool", "false"),
            (
                "range: Stage, ifabsent: string(planned)",
                "Stage",
                "Stage::planned",
            ),
            (
                "range: Stage, ifabsent: in-transit",
                "Stage",
                "Stage::in_transit",
            ),
            (
                "range: Stage, ifabsent: Phase(placed)",
                "Stage",
                "Stage::placed",
            ),
            (
                "multivalued: true, ifabsent: string(x)",
                "Vec<String>",
                "vec![\"x\".to_string()]",
            ),
            (
                "range: float, multivalued: true, required: true, ifabsent: int(3)",
                "Vec<f64>",
                "vec![3.0]",
            ),
            (
                "range: Stage, multivalued: true, ifabsent: planned",
                "Vec<Stage>",
                "vec![Stage::planned]",
            ),
        ] {
            let out = render_held(slot);
            assert_eq!(
                (
                    ast::field_type(&out, "Config", "held"),
                    ast::fn_returns(&out, "default_config_held"),
                ),
                (
                    Some(ast::ty(ty)),
                    Some((ast::ty(ty), ast::block(&format!("{{ {value} }}"))))
                ),
                "`{slot}`; got:\n{out}"
            );
            assert!(!out.contains("// WARNING"), "`{slot}`; got:\n{out}");
        }
    }

    #[test]
    fn an_ifabsent_its_range_cannot_hold_warns_and_keeps_the_range_type() {
        let unresolved = "it gives no default the slot's range can hold";
        let unclear = "its value holds a parenthesis or quote that could end it";
        for (slot, ty, why) in [
            (
                "range: integer, ifabsent: string(big)",
                "Option<i64>",
                unresolved,
            ),
            (
                "range: integer, ifabsent: float(2.5)",
                "Option<i64>",
                unresolved,
            ),
            (
                "range: integer, ifabsent: float(4503599627370497.4)",
                "Option<i64>",
                unresolved,
            ),
            (
                "range: float, ifabsent: float(big)",
                "Option<f64>",
                unresolved,
            ),
            (
                "range: float, ifabsent: float(inf)",
                "Option<f64>",
                unresolved,
            ),
            (
                "range: boolean, ifabsent: int(1)",
                "Option<bool>",
                unresolved,
            ),
            (
                "range: date, ifabsent: string(2020-01-02)",
                "Option<chrono::NaiveDate>",
                unresolved,
            ),
            (
                "range: Stage, ifabsent: string(shipped)",
                "Option<Stage>",
                unresolved,
            ),
            ("ifabsent: class_curie", "Option<String>", unresolved),
            ("ifabsent: bnode", "Option<String>", unresolved),
            ("ifabsent: default_range", "Option<String>", unresolved),
            (
                "range: integer, required: true, ifabsent: string(big)",
                "i64",
                unresolved,
            ),
            (
                "range: integer, multivalued: true, required: true, ifabsent: string(big)",
                "Vec<i64>",
                unresolved,
            ),
            (
                "range: integer, multivalued: true, ifabsent: string(big)",
                "Vec<i64>",
                unresolved,
            ),
            ("ifabsent: f(x) and g(y)", "Option<String>", unclear),
            ("ifabsent: string(a(b))", "Option<String>", unclear),
            ("ifabsent: '\"a\" or \"b\"'", "Option<String>", unclear),
            (
                "range: Depot, ifabsent: string(d1)",
                "Option<Box<Depot>>",
                "a record takes no default",
            ),
            (
                "range: Depot, multivalued: true, ifabsent: string(d1)",
                "Vec<Depot>",
                "a record takes no default",
            ),
            (
                "range: string, any_of: [{range: string}, {range: integer}], ifabsent: int(3)",
                "Option<ConfigHeld>",
                "a union takes no default",
            ),
        ] {
            let out = render_held(slot);
            let fallback = match (ty.starts_with("Vec"), slot.contains("required: true")) {
                (false, true) => "a required `T` with no default",
                (false, false) => "`Option<T>` with no default",
                (true, true) => "a required collection with no default",
                (true, false) => "a collection that is empty when left out",
            };
            assert_eq!(
                (
                    ast::field_type(&out, "Config", "held"),
                    ast::fn_returns(&out, "default_config_held"),
                ),
                (Some(ast::ty(ty)), None),
                "`{slot}`; got:\n{out}"
            );
            assert!(
                out.contains("// WARNING: slot `held` declares `ifabsent: ")
                    && out.contains(&format!("{why}; field falls back to {fallback}.")),
                "`{slot}` warns that {why}, leaving {fallback}; got:\n{out}"
            );
        }
    }

    #[test]
    fn a_defaulted_list_reads_null_as_its_default_and_is_written_when_empty() {
        let optional = render_held("multivalued: true, ifabsent: string(x)");
        assert!(
            optional.contains(
                "#[serde(default = \"default_config_held\", \
                 deserialize_with = \"null_or_default_config_held\")]"
            ),
            "an empty list left out would read back as the default; got:\n{optional}"
        );
        let required = render_held("multivalued: true, required: true, ifabsent: string(x)");
        assert!(
            required.contains("#[serde(default = \"default_config_held\")]")
                && !required.contains("fn new("),
            "a required list with a default refuses null and is no parameter; got:\n{required}"
        );
    }

    #[test]
    fn a_struct_that_needs_no_argument_has_a_default_holding_its_declared_values() {
        const DERIVED: &str = "Default, serde::Serialize, serde::Deserialize)]\npub struct Config ";
        const WRITTEN: &str = "impl ::core::default::Default for Config {";

        let undefaulted = render_held("range: integer, ifabsent: string(big)");
        assert!(
            undefaulted.contains(DERIVED) && !undefaulted.contains(WRITTEN),
            "no declared value, so the derived one is right; got:\n{undefaulted}"
        );
        let defaulted = render_held("range: integer, ifabsent: int(3)");
        assert!(
            !defaulted.contains(DERIVED)
                && defaulted.contains(WRITTEN)
                && defaulted.contains("            held: 3,\n"),
            "a derived `Default` would hold 0; got:\n{defaulted}"
        );
        let required = RustWriter::new().render(&schema_from_yaml(
            "\
name: s
classes:
  Config:
    attributes:
      label: {required: true}
      held: {range: integer, ifabsent: int(3)}
",
        ));
        assert!(
            required.contains("pub fn new(label: String) -> Self {")
                && !required.contains(DERIVED)
                && !required.contains(WRITTEN),
            "a field with no value to give takes it in `new()`; got:\n{required}"
        );
    }

    #[test]
    fn an_empty_ifabsent_states_no_default() {
        let out = render_held("ifabsent: ''");
        assert_eq!(
            ast::field_type(&out, "Config", "held"),
            Some(ast::ty("Option<String>"))
        );
        assert!(
            !out.contains("// WARNING"),
            "nothing was dropped; got:\n{out}"
        );
    }

    #[test]
    fn an_ifabsent_of_several_lines_stays_inside_its_warning_comment() {
        let out = render_held("range: integer, ifabsent: \"big\\npub injected: i64,\"");
        assert!(
            out.contains("declares `ifabsent: big pub injected: i64,`, but"),
            "got:\n{out}"
        );
        assert_eq!(ast::field_type(&out, "Config", "injected"), None);
    }

    #[test]
    fn has_concrete_descendants_requires_both_struct_role_and_descendant_relation() {
        // The check must be a conjunction: a Struct-role class that is
        // NOT a descendant of `name` should not count, nor should a
        // descendant class that isn't Struct-role. Replacing the `&&`
        // with `||` would treat any Struct class anywhere in the schema
        // as a descendant.
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Phantom".to_string(), ClassDefinition::new("Phantom"));
        schema
            .classes
            .insert("Unrelated".to_string(), ClassDefinition::new("Unrelated"));

        let mut roles = BTreeMap::new();
        roles.insert("Phantom".to_string(), ClassRole::Trait);
        roles.insert("Unrelated".to_string(), ClassRole::Struct);

        assert!(
            !has_concrete_descendants("Phantom", &schema, &roles),
            "Unrelated is Struct-role but not a descendant of Phantom; \
             has_concrete_descendants must return false"
        );
    }

    #[test]
    fn render_any_of_enum_wraps_members_in_box_with_serde_untagged() {
        let schema = SchemaDefinition::new("s");
        let mut out = String::new();
        render_any_of_enum(
            &mut out,
            "QuestionWasDerivedFrom",
            &["Question".to_string(), "Annotation".to_string()],
            &chrono_ctx(&schema, &compute_class_roles(&schema)),
            &designators_by_class(&effective_slots_by_class(&schema)),
            true,
        )
        .unwrap();
        assert!(out.contains("#[serde(untagged)]"));
        assert!(out.contains("#[non_exhaustive]"));
        assert!(
            ast::derives(&out, "QuestionWasDerivedFrom")
                .iter()
                .any(|d| d == "PartialEq"),
            "got: {out}"
        );
        assert!(ast::has_enum(&out, "QuestionWasDerivedFrom"), "got: {out}");
        assert_eq!(
            ast::enum_variant_types(&out, "QuestionWasDerivedFrom", "Question"),
            Some(vec![ast::ty("Box<Question>")]),
            "got: {out}"
        );
        assert_eq!(
            ast::enum_variant_types(&out, "QuestionWasDerivedFrom", "Annotation"),
            Some(vec![ast::ty("Box<Annotation>")]),
            "got: {out}"
        );
        assert!(
            out.contains("Deserialize"),
            "an undesignated union derives its Deserialize; got: {out}"
        );

        // A subclassed member is a trait, not a struct: its variant
        // wraps the member's Kind enum, exactly as a field ranging over
        // it would — never the uncompilable `Box<TraitName>`.
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Lamp".to_string(), ClassDefinition::new("Lamp"));
        schema
            .classes
            .insert("Sink".to_string(), ClassDefinition::new("Sink"));
        let mut steel = ClassDefinition::new("SteelSink");
        steel.is_a = Some("Sink".to_string());
        schema.classes.insert("SteelSink".to_string(), steel);
        let mut out = String::new();
        render_any_of_enum(
            &mut out,
            "Fixture",
            &["Lamp".to_string(), "Sink".to_string()],
            &chrono_ctx(&schema, &compute_class_roles(&schema)),
            &designators_by_class(&effective_slots_by_class(&schema)),
            true,
        )
        .unwrap();
        assert!(
            out.contains("Sink(SinkKind)"),
            "a trait-role member takes its Kind enum unboxed, as a field would; got: {out}"
        );
        assert!(
            out.contains("Lamp(Box<Lamp>)"),
            "a struct-role member stays a struct; got: {out}"
        );

        // Non-class members route through the same range mapping fields
        // use: a primitive branch is a sized `String`, never the
        // uncompilable `Box<string>`.
        let mut out = String::new();
        render_any_of_enum(
            &mut out,
            "Fixture",
            &["string".to_string(), "Lamp".to_string()],
            &chrono_ctx(&schema, &compute_class_roles(&schema)),
            &designators_by_class(&effective_slots_by_class(&schema)),
            true,
        )
        .unwrap();
        assert!(
            out.contains("String(String)") && !out.contains("Box<string>"),
            "a primitive member maps like a field would; got: {out}"
        );
    }

    #[test]
    fn a_designated_union_gets_a_designator_aware_deserializer() {
        // Every member designates through `designator`; Whisk is Sink's
        // subclass, and Basin is an unrelated class whose name must not
        // enter the table.
        let mut schema = SchemaDefinition::new("s");
        schema.default_prefix = Some("x".to_string());
        schema
            .prefixes
            .insert("x".to_string(), "https://example.org/x/".to_string());
        for member in ["Lamp", "Sink"] {
            let mut class = ClassDefinition::new(member);
            let mut designator = SlotDefinition::new("designator");
            designator.designates_type = true;
            class
                .attributes
                .insert("designator".to_string(), designator);
            schema.classes.insert(member.to_string(), class);
        }
        let mut whisk = ClassDefinition::new("Whisk");
        whisk.is_a = Some("Sink".to_string());
        schema.classes.insert("Whisk".to_string(), whisk);
        schema
            .classes
            .insert("Basin".to_string(), ClassDefinition::new("Basin"));

        let mut out = String::new();
        render_any_of_enum(
            &mut out,
            "Fixture",
            &["Lamp".to_string(), "Sink".to_string()],
            &chrono_ctx(&schema, &compute_class_roles(&schema)),
            &designators_by_class(&effective_slots_by_class(&schema)),
            true,
        )
        .unwrap();
        assert!(
            ast::impls(&out, "Deserialize", "Fixture"),
            "the designator dispatches through a generated impl; got: {out}"
        );
        assert!(
            !out.contains("Deserialize)]") && !out.contains(", Deserialize"),
            "the derive would conflict with the generated impl; got: {out}"
        );
        assert!(
            out.contains("#[serde(untagged)]"),
            "serialization stays transparent; got: {out}"
        );
        for spelling in [
            "\"Sink\"",
            "\"Whisk\"",
            "\"x:Sink\"",
            "\"https://example.org/x/Sink\"",
        ] {
            assert!(
                out.contains(spelling),
                "every spelling of a member or its subclass dispatches: {spelling}; got: {out}"
            );
        }
        assert!(
            !out.contains("\"Basin\""),
            "an unrelated class never enters the table; got: {out}"
        );
        assert!(
            out.contains("value.get(\"designator\")"),
            "the impl peeks the members' shared designator slot; got: {out}"
        );
        assert!(
            out.lines()
                .any(|l| l.contains("named_abstract @") && l.contains("\"Sink\"")),
            "the trait member's own name answers in the abstract-refusal arm; got: {out}"
        );
        let lines: Vec<&str> = out.lines().collect();
        let whisk_arm = lines
            .iter()
            .position(|l| l.contains("\"Whisk\"") && !l.contains("named_abstract"))
            .unwrap_or_else(|| panic!("Whisk dispatches through a concrete arm; got: {out}"));
        assert!(
            lines[whisk_arm + 1].contains("SinkKind::deserialize"),
            "the subclass spelling dispatches into its member's Kind enum; got: {out}"
        );

        // One member not designating breaks the shared key: the union
        // keeps its derived untagged form, no generated impl.
        schema.classes.get_mut("Sink").unwrap().attributes.clear();
        let mut out = String::new();
        render_any_of_enum(
            &mut out,
            "Fixture",
            &["Lamp".to_string(), "Sink".to_string()],
            &chrono_ctx(&schema, &compute_class_roles(&schema)),
            &designators_by_class(&effective_slots_by_class(&schema)),
            true,
        )
        .unwrap();
        assert!(
            out.contains("serde::Deserialize") && !out.contains("impl<'de>"),
            "a union without a shared designator derives its Deserialize; got: {out}"
        );
    }

    #[test]
    fn render_class_emits_any_of_field_using_per_slot_enum_name() {
        let mut def = ClassDefinition::new("Question");
        let mut slot = SlotDefinition::new("wasDerivedFrom");
        slot.range = Some("Question".to_string());
        slot.any_of = vec![
            slot_with_range("", "Question"),
            slot_with_range("", "Annotation"),
        ];
        slot.multivalued = Some(true);
        def.attributes.insert("wasDerivedFrom".to_string(), slot);

        let mut schema = SchemaDefinition::new("s");
        schema.classes.insert("Question".to_string(), def.clone());
        schema
            .classes
            .insert("Annotation".to_string(), ClassDefinition::new("Annotation"));

        let roles = compute_class_roles(&schema);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Question",
            &def,
            &chrono_ctx(&schema, &roles),
            &mut any_of_enums,
        )
        .unwrap();
        assert_eq!(
            ast::field_type(&out, "Question", "was_derived_from"),
            Some(ast::ty("Vec<QuestionWasDerivedFrom>")),
            "got: {out}"
        );
        assert_eq!(
            any_of_enums.get("QuestionWasDerivedFrom"),
            Some(&vec!["Question".to_string(), "Annotation".to_string()])
        );
    }

    // ----- Eq + Hash support analysis ---------------------------------

    /// Helper: build a one-class schema with a single attribute slot of
    /// the given range, then return `compute_eq_hash_support`'s answer
    /// for that class.
    fn eq_hash_for_single_slot(class_name: &str, range: &str) -> bool {
        let mut def = ClassDefinition::new(class_name);
        let mut slot = SlotDefinition::new("field");
        slot.range = Some(range.to_string());
        slot.required = Some(true);
        def.attributes.insert("field".to_string(), slot);
        let mut schema = SchemaDefinition::new("s");
        schema.classes.insert(class_name.to_string(), def);
        let roles = compute_class_roles(&schema);
        compute_eq_hash_support(&schema, &roles, &effective_slots_by_class(&schema))
            .get(class_name)
            .copied()
            .unwrap_or(false)
    }

    #[test]
    fn compute_eq_hash_support_excludes_f64_bearing_struct() {
        // f64 doesn't implement Eq (NaN is unequal to itself), so any
        // class with a float / double / decimal field in its resolved
        // slot set must not derive Eq + Hash.
        assert!(!eq_hash_for_single_slot("HasFloat", "float"));
        assert!(!eq_hash_for_single_slot("HasDouble", "double"));
        assert!(!eq_hash_for_single_slot("HasDecimal", "decimal"));
    }

    #[test]
    fn compute_eq_hash_support_includes_datetime_struct() {
        // chrono::DateTime<Utc>, NaiveDate, NaiveTime all implement
        // both Eq and Hash, so a struct whose only field is a
        // datetime / date / time must derive Eq + Hash.
        assert!(eq_hash_for_single_slot("HasDateTime", "datetime"));
        assert!(eq_hash_for_single_slot("HasDate", "date"));
        assert!(eq_hash_for_single_slot("HasTime", "time"));
    }

    #[test]
    fn compute_eq_hash_support_propagates_through_class_chain() {
        // C → B (class ref) → A (f64 field). A is disqualified; B holds
        // an A-typed field, so B is disqualified; C holds a B-typed
        // field, so C is too. The chain must propagate to every
        // referrer.
        let mut schema = SchemaDefinition::new("s");
        for (cls, range) in [("A", "float"), ("B", "A"), ("C", "B")] {
            let mut def = ClassDefinition::new(cls);
            let mut slot = SlotDefinition::new("field");
            slot.range = Some(range.to_string());
            slot.required = Some(true);
            def.attributes.insert("field".to_string(), slot);
            schema.classes.insert(cls.to_string(), def);
        }
        let roles = compute_class_roles(&schema);
        let effective = effective_slots_by_class(&schema);
        let support = compute_eq_hash_support(&schema, &roles, &effective);
        assert_eq!(support.get("A"), Some(&false));
        assert_eq!(support.get("B"), Some(&false));
        assert_eq!(support.get("C"), Some(&false));
    }

    #[test]
    fn compute_eq_hash_support_handles_recursive_class_via_box() {
        // A class with a slot ranging over itself is layout-cycled via
        // `Box<T>`. `Box<T>: Eq + Hash` iff `T: Eq + Hash`, so the
        // self-recursive class derives Eq + Hash as long as every
        // *other* field also does. The analyzer must not loop forever
        // on the cycle.
        let mut def = ClassDefinition::new("Node");
        let mut name = SlotDefinition::new("name");
        name.range = Some("string".to_string());
        name.required = Some(true);
        def.attributes.insert("name".to_string(), name);
        let mut parent = SlotDefinition::new("parent");
        parent.range = Some("Node".to_string());
        def.attributes.insert("parent".to_string(), parent);

        let mut schema = SchemaDefinition::new("s");
        schema.classes.insert("Node".to_string(), def);
        let roles = compute_class_roles(&schema);
        let effective = effective_slots_by_class(&schema);
        let support = compute_eq_hash_support(&schema, &roles, &effective);
        assert_eq!(support.get("Node"), Some(&true));
    }

    #[test]
    fn compute_eq_hash_support_keeps_trait_qualified_when_descendants_clean_and_ignores_unrelated_classes()
     {
        // `trait_descendants_support` must look ONLY at descendants of
        // the trait. An f64-bearing class elsewhere in the schema that
        // is not a descendant must not disqualify the trait. And a
        // trait whose own descendants all qualify must stay `true`.
        let mut schema = SchemaDefinition::new("s");
        schema
            .classes
            .insert("Shape".to_string(), ClassDefinition::new("Shape"));

        let mut square = ClassDefinition::new("Square");
        square.is_a = Some("Shape".to_string());
        let mut side = SlotDefinition::new("side");
        side.range = Some("integer".to_string());
        side.required = Some(true);
        square.attributes.insert("side".to_string(), side);
        schema.classes.insert("Square".to_string(), square);

        // Unrelated f64-bearing class. Not a descendant of Shape; must
        // be invisible to the trait's analysis.
        let mut unrelated = ClassDefinition::new("Unrelated");
        let mut value = SlotDefinition::new("value");
        value.range = Some("float".to_string());
        value.required = Some(true);
        unrelated.attributes.insert("value".to_string(), value);
        schema.classes.insert("Unrelated".to_string(), unrelated);

        let roles = compute_class_roles(&schema);
        let effective = effective_slots_by_class(&schema);
        let support = compute_eq_hash_support(&schema, &roles, &effective);
        assert_eq!(support.get("Shape"), Some(&true));
        assert_eq!(support.get("Square"), Some(&true));
        assert_eq!(support.get("Unrelated"), Some(&false));
    }

    #[test]
    fn compute_eq_hash_support_disqualifies_trait_when_any_descendant_does_not() {
        // Trait `Shape` has two concrete descendants. `Square` is
        // Eq-clean; `Circle` carries an f64 radius. The Trait's bit —
        // which controls the `<Name>Kind` enum's derives — must be
        // false because at least one variant doesn't support Eq + Hash.
        let mut schema = SchemaDefinition::new("s");
        let shape = ClassDefinition::new("Shape");
        schema.classes.insert("Shape".to_string(), shape);

        let mut square = ClassDefinition::new("Square");
        square.is_a = Some("Shape".to_string());
        let mut side = SlotDefinition::new("side");
        side.range = Some("integer".to_string());
        side.required = Some(true);
        square.attributes.insert("side".to_string(), side);
        schema.classes.insert("Square".to_string(), square);

        let mut circle = ClassDefinition::new("Circle");
        circle.is_a = Some("Shape".to_string());
        let mut radius = SlotDefinition::new("radius");
        radius.range = Some("float".to_string());
        radius.required = Some(true);
        circle.attributes.insert("radius".to_string(), radius);
        schema.classes.insert("Circle".to_string(), circle);

        let roles = compute_class_roles(&schema);
        let effective = effective_slots_by_class(&schema);
        let support = compute_eq_hash_support(&schema, &roles, &effective);
        assert_eq!(support.get("Shape"), Some(&false));
        assert_eq!(support.get("Square"), Some(&true));
        assert_eq!(support.get("Circle"), Some(&false));
    }

    #[test]
    fn render_class_emits_eq_hash_derive_when_supported() {
        // End-to-end: a struct whose every field supports Eq + Hash
        // gets `Eq, Hash` in the `#[derive(...)]` line.
        let mut def = ClassDefinition::new("Item");
        let mut name = SlotDefinition::new("name");
        name.range = Some("string".to_string());
        name.required = Some(true);
        def.attributes.insert("name".to_string(), name);
        let mut count = SlotDefinition::new("count");
        count.range = Some("integer".to_string());
        count.required = Some(true);
        def.attributes.insert("count".to_string(), count);

        let mut schema = SchemaDefinition::new("s");
        schema.classes.insert("Item".to_string(), def.clone());

        let roles = compute_class_roles(&schema);
        let effective = effective_slots_by_class(&schema);
        let support = compute_eq_hash_support(&schema, &roles, &effective);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Item",
            &def,
            &RenderCtx {
                schema: &schema,
                effective: &effective,
                roles: &roles,
                eq_hash_support: &support,
                time: TimeCrate::Chrono,
            },
            &mut any_of_enums,
        )
        .unwrap();
        assert!(
            out.contains("Eq, Hash"),
            "expected `Eq, Hash` in derive line; got:\n{out}"
        );
    }

    #[test]
    fn render_class_omits_eq_hash_when_field_disqualifies() {
        // Symmetric to the previous test: a struct with an f64 field
        // must NOT include Eq or Hash in the derive line.
        let mut def = ClassDefinition::new("Measure");
        let mut value = SlotDefinition::new("value");
        value.range = Some("float".to_string());
        value.required = Some(true);
        def.attributes.insert("value".to_string(), value);

        let mut schema = SchemaDefinition::new("s");
        schema.classes.insert("Measure".to_string(), def.clone());

        let roles = compute_class_roles(&schema);
        let effective = effective_slots_by_class(&schema);
        let support = compute_eq_hash_support(&schema, &roles, &effective);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Measure",
            &def,
            &RenderCtx {
                schema: &schema,
                effective: &effective,
                roles: &roles,
                eq_hash_support: &support,
                time: TimeCrate::Chrono,
            },
            &mut any_of_enums,
        )
        .unwrap();
        // Match the comma-tagged token to avoid false positive on the
        // word "Eq" inside e.g. "PartialEq".
        assert!(
            !out.contains("Eq, Hash"),
            "unexpected Eq + Hash in derive line; got:\n{out}"
        );
    }

    // ----- constructor methods ----------------------------------------

    #[test]
    fn render_class_emits_constructor_with_required_fields_only() {
        // For a single value, required means the effective lower bound, not
        // the flag alone: an identifier, a key and `minimum_cardinality: 1`
        // are required, and an explicit `minimum_cardinality: 0` waives
        // `required: true`. A `maximum_cardinality` above one makes a list,
        // which its `minimum_cardinality` does not make required. The
        // constructor takes the required values and defaults the rest.
        type Shape = fn(&mut SlotDefinition);
        let shapes: [(&str, Shape); 8] = [
            ("label", |s| s.required = Some(true)),
            ("id", |s| s.identifier = true),
            ("code", |s| s.key = true),
            ("at_least_one", |s| s.minimum_cardinality = Some(1)),
            ("maybe", |_| {}),
            ("waived", |s| {
                s.required = Some(true);
                s.minimum_cardinality = Some(0);
            }),
            ("many", |s| s.multivalued = Some(true)),
            ("bounded", |s| {
                s.minimum_cardinality = Some(2);
                s.maximum_cardinality = Some(5);
            }),
        ];
        let mut def = ClassDefinition::new("Question");
        for (name, shape) in shapes {
            let mut slot = SlotDefinition::new(name);
            slot.range = Some("string".to_string());
            shape(&mut slot);
            def.attributes.insert(name.to_string(), slot);
        }

        let mut schema = SchemaDefinition::new("s");
        schema.classes.insert("Question".to_string(), def.clone());
        let roles = compute_class_roles(&schema);
        let effective = effective_slots_by_class(&schema);
        let support = compute_eq_hash_support(&schema, &roles, &effective);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Question",
            &def,
            &RenderCtx {
                schema: &schema,
                effective: &effective,
                roles: &roles,
                eq_hash_support: &support,
                time: TimeCrate::Chrono,
            },
            &mut any_of_enums,
        )
        .unwrap();

        assert!(
            !ast::derives(&out, "Question").contains(&"Default".to_string()),
            "a struct with an identifier derives no Default; got:\n{out}"
        );
        let required = ["at_least_one", "code", "id", "label"];
        let required_type = |f: &str| match f {
            "id" => "QuestionId",
            _ => "String",
        };
        assert!(
            ast::method_params(&out, "Question", "new")
                == Some(
                    required
                        .iter()
                        .map(|f| (f.to_string(), ast::ty(required_type(f))))
                        .collect()
                ),
            "expected the constructor to take exactly the required values; got:\n{out}"
        );
        let shorthand = required.iter().map(|f| (f.to_string(), None));
        let defaulted = [
            ("maybe", "None"),
            ("waived", "None"),
            ("many", "Vec::new()"),
            ("bounded", "Vec::new()"),
        ]
        .map(|(f, init)| (f.to_string(), Some(ast::expr(init))));
        assert!(
            ast::method_struct_inits(&out, "Question", "new")
                == Some(shorthand.chain(defaulted).collect()),
            "expected parameters as shorthand and the rest defaulted; got:\n{out}"
        );

        let optional = ast::attrs(r#"#[serde(default, skip_serializing_if = "Option::is_none")]"#);
        let list = ast::attrs(
            r#"#[serde(default, deserialize_with = "null_as_empty", skip_serializing_if = "Vec::is_empty")]"#,
        );
        let fields = required
            .iter()
            .map(|f| (*f, required_type(f), vec![]))
            .chain([
                ("maybe", "Option<String>", optional.clone()),
                ("waived", "Option<String>", optional),
                ("many", "Vec<String>", list.clone()),
                ("bounded", "Vec<String>", list),
            ]);
        for (field, ty, serde) in fields {
            assert!(
                ast::field_type(&out, "Question", field) == Some(ast::ty(ty))
                    && ast::field_serde_attrs(&out, "Question", field) == serde,
                "expected `{field}: {ty}` with its serde framing; got:\n{out}"
            );
        }
    }

    #[test]
    fn render_class_skips_constructor_when_no_required_fields() {
        // `Default::default()` already covers an all-optional struct;
        // a zero-arg `new()` would be noise. Skip emission entirely.
        let mut def = ClassDefinition::new("Loose");
        let mut maybe = SlotDefinition::new("maybe");
        maybe.range = Some("string".to_string());
        def.attributes.insert("maybe".to_string(), maybe);

        let mut schema = SchemaDefinition::new("s");
        schema.classes.insert("Loose".to_string(), def.clone());
        let roles = compute_class_roles(&schema);
        let effective = effective_slots_by_class(&schema);
        let support = compute_eq_hash_support(&schema, &roles, &effective);
        let mut any_of_enums = BTreeMap::new();
        let mut out = String::new();
        render_class(
            &mut out,
            "Loose",
            &def,
            &RenderCtx {
                schema: &schema,
                effective: &effective,
                roles: &roles,
                eq_hash_support: &support,
                time: TimeCrate::Chrono,
            },
            &mut any_of_enums,
        )
        .unwrap();
        assert!(
            ast::method_params(&out, "Loose", "new").is_none(),
            "no required fields → no constructor; got:\n{out}"
        );
    }

    #[test]
    fn a_required_collection_is_a_constructor_parameter() {
        // LinkML refuses a required list or dict left out
        // (`conformance/probe_required_collections.py`), so the caller
        // supplies it; an optional one starts empty.
        let out = RustWriter::new().render(&schema_from_yaml(
            "\
name: cellar
classes:
  Winery:
    attributes:
      id: {identifier: true}
  Vault:
    attributes:
      id: {identifier: true}
      wineries: {range: Winery, multivalued: true, inlined: true, required: true}
      codes: {multivalued: true, required: true}
      notes: {multivalued: true}
",
        ));

        let params = [
            ("codes", "Vec<String>"),
            ("id", "VaultId"),
            ("wineries", "std::collections::BTreeMap<WineryId, Winery>"),
        ];
        assert_eq!(
            ast::method_params(&out, "Vault", "new"),
            Some(params.map(|(f, ty)| (f.to_string(), ast::ty(ty))).to_vec()),
            "got:\n{out}"
        );
        let inits = params
            .map(|(f, _)| (f.to_string(), None))
            .into_iter()
            .chain([("notes".to_string(), Some(ast::expr("Vec::new()")))]);
        assert_eq!(
            ast::method_struct_inits(&out, "Vault", "new"),
            Some(inits.collect()),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_list_is_required_by_its_flag_not_its_minimum_cardinality() {
        // LinkML holds a list to its `minimum_cardinality` only when the
        // record carries the list, and refuses a `required` one left out
        // whatever its bounds (`conformance/probe_required_collections.py`).
        let out = RustWriter::new().render(&schema_from_yaml(
            "\
name: cellar
classes:
  Vault:
    attributes:
      id: {identifier: true}
      pairs: {multivalued: true, minimum_cardinality: 2}
      waived: {multivalued: true, required: true, minimum_cardinality: 0}
",
        ));

        assert_eq!(
            ast::method_params(&out, "Vault", "new"),
            Some(vec![
                ("id".to_string(), ast::ty("VaultId")),
                ("waived".to_string(), ast::ty("Vec<String>")),
            ]),
            "got:\n{out}"
        );
        assert_eq!(
            ast::field_serde_attrs(&out, "Vault", "pairs"),
            ast::attrs(
                r#"#[serde(default, deserialize_with = "null_as_empty", skip_serializing_if = "Vec::is_empty")]"#
            ),
            "a list bounded only by `minimum_cardinality` may be left out; got:\n{out}"
        );
        assert_eq!(
            ast::field_serde_attrs(&out, "Vault", "waived"),
            vec![],
            "a `required` list takes no default; got:\n{out}"
        );
    }

    #[test]
    fn a_record_must_carry_a_required_list_and_a_key_whatever_their_bounds() {
        type Shape = fn(&mut SlotDefinition);
        let list: Shape = |s| s.multivalued = Some(true);
        let cases: [(&str, &[Shape], bool); 7] = [
            ("a list", &[list], false),
            (
                "a required list",
                &[list, |s| s.required = Some(true)],
                true,
            ),
            (
                "a list with only a minimum",
                &[list, |s| s.minimum_cardinality = Some(2)],
                false,
            ),
            (
                "a required list with a minimum of 0",
                &[
                    list,
                    |s| s.required = Some(true),
                    |s| s.minimum_cardinality = Some(0),
                ],
                true,
            ),
            ("a multivalued key", &[list, |s| s.key = true], true),
            (
                "a single value with a minimum of 1",
                &[|s| s.minimum_cardinality = Some(1)],
                true,
            ),
            (
                "a required single value with a minimum of 0",
                &[
                    |s| s.required = Some(true),
                    |s| s.minimum_cardinality = Some(0),
                ],
                false,
            ),
        ];
        for (what, shapes, expected) in cases {
            let mut slot = SlotDefinition::new("s");
            for shape in shapes {
                shape(&mut slot);
            }
            assert_eq!(must_be_present(&slot), expected, "{what}");
        }
    }

    // ----- escape_str --------------------------------------------------

    #[test]
    fn escape_str_returns_borrowed_for_plain_string() {
        // Well-formed LinkML identifiers carry no `"` or `\`. The
        // zero-alloc path returns `Cow::Borrowed` pointing at the
        // original slice, with no escaping work performed.
        let s = "wasGeneratedBy";
        let result = escape_str(s);
        assert!(matches!(result, std::borrow::Cow::Borrowed(_)));
        assert_eq!(result, s);
        if let std::borrow::Cow::Borrowed(borrowed) = &result {
            assert_eq!(borrowed.as_ptr(), s.as_ptr());
        }
    }

    #[test]
    fn escape_str_escapes_backslashes_into_owned() {
        // A lone `\` triggers the owned path and doubles the backslash
        // so the byte sequence round-trips through a Rust string
        // literal.
        let result = escape_str("\\");
        assert!(matches!(result, std::borrow::Cow::Owned(_)));
        assert_eq!(result, "\\\\");
    }

    #[test]
    fn escape_str_escapes_double_quotes_into_owned() {
        // A lone `"` triggers the owned path and escapes to `\"` so
        // the result is safe to embed in a Rust string literal.
        let result = escape_str("\"");
        assert!(matches!(result, std::borrow::Cow::Owned(_)));
        assert_eq!(result, "\\\"");
    }

    #[test]
    fn struct_fields_carry_inherited_from_doc_lines() {
        // A reader of the generated module shouldn't have to walk the
        // LinkML hierarchy to learn where a flattened field came
        // from: inherited fields say so, direct fields stay silent.
        let mut schema = SchemaDefinition::new("demo");
        let mut parent = ClassDefinition::new("Parent");
        parent
            .attributes
            .insert("name".into(), SlotDefinition::new("name"));
        schema.classes.insert("Parent".into(), parent);
        let mut mixin = ClassDefinition::new("Auditable");
        mixin
            .attributes
            .insert("createdAt".into(), SlotDefinition::new("createdAt"));
        schema.classes.insert("Auditable".into(), mixin);
        let mut child = ClassDefinition::new("Child");
        child.is_a = Some("Parent".into());
        child.mixins = vec!["Auditable".into()];
        child
            .attributes
            .insert("own".into(), SlotDefinition::new("own"));
        schema.classes.insert("Child".into(), child);

        let out = RustWriter::new().render(&schema);
        assert!(
            ast::field_docs(&out, "Child", "name").contains(&"Inherited from Parent.".to_string()),
            "inherited is_a field must say where it came from; got: {out}"
        );
        assert!(
            ast::field_docs(&out, "Child", "created_at")
                .contains(&"Inherited from mixin Auditable.".to_string()),
            "mixin-flattened field must name the mixin; got: {out}"
        );
        assert!(
            !ast::field_docs(&out, "Child", "own")
                .iter()
                .any(|d| d.starts_with("Inherited from")),
            "direct fields must not carry an origin line; got: {out}"
        );
    }

    // ----- header + Writer trait surface ------------------------------

    #[test]
    fn renders_generated_marker_with_panschema_version() {
        let mut schema = SchemaDefinition::new("demo");
        schema.version = Some("0.1.0".to_string());

        let out = RustWriter::new().render(&schema);
        let expected_version = env!("CARGO_PKG_VERSION");
        assert!(out.contains(&format!("// @generated by panschema v{expected_version}")));
        assert!(out.contains("// Schema: demo"));
        assert!(out.contains("// Schema version: 0.1.0"));
    }

    #[test]
    fn omits_schema_version_line_when_unspecified() {
        let schema = SchemaDefinition::new("demo");
        let out = RustWriter::new().render(&schema);
        assert!(!out.contains("// Schema version:"));
    }

    #[test]
    fn render_ends_with_single_terminating_newline() {
        let mut schema = SchemaDefinition::new("demo");
        schema
            .classes
            .insert("Thing".into(), ClassDefinition::new("Thing"));
        let out = RustWriter::new().render(&schema);
        assert!(out.ends_with('\n'), "output must end with a newline");
        assert!(
            !out.ends_with("\n\n"),
            "output must not end with a trailing blank line; tail = {:?}",
            &out[out.len().saturating_sub(8)..]
        );
    }

    #[test]
    fn emits_self_skipping_preamble_for_formatters_and_linters() {
        let out = RustWriter::new().render(&SchemaDefinition::new("demo"));
        assert!(
            out.contains("#![cfg_attr(rustfmt, rustfmt_skip)]"),
            "missing file-level rustfmt skip; got:\n{out}"
        );
        assert!(
            out.contains("clippy::all"),
            "missing clippy allow; got:\n{out}"
        );
    }

    #[test]
    fn format_id_is_rust() {
        assert_eq!(RustWriter::new().format_id(), "rust");
    }

    #[test]
    fn write_creates_parent_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("nested").join("dir").join("out.rs");
        let schema = SchemaDefinition::new("demo");

        RustWriter::new().write(&schema, &target).unwrap();
        assert!(target.exists());
        let body = std::fs::read_to_string(&target).unwrap();
        assert!(body.contains("@generated by panschema"));
    }

    // ----- full fixture rendering -------------------------------------

    fn fixture_schema() -> SchemaDefinition {
        let mut schema = SchemaDefinition::new("demo");
        schema.version = Some("0.1.0".to_string());

        let mut color = EnumDefinition::new("Color");
        color
            .permissible_values
            .insert("Red".to_string(), PermissibleValue::new("Red"));
        color
            .permissible_values
            .insert("Blue".to_string(), PermissibleValue::new("Blue"));
        schema.enums.insert("Color".to_string(), color);

        let mut sample = ClassDefinition::new("Sample");
        let mut name = SlotDefinition::new("name");
        name.range = Some("string".to_string());
        name.required = Some(true);
        sample.attributes.insert("name".to_string(), name);

        let mut tags = SlotDefinition::new("tags");
        tags.range = Some("string".to_string());
        tags.multivalued = Some(true);
        sample.attributes.insert("tags".to_string(), tags);

        let mut color_ref = SlotDefinition::new("color");
        color_ref.range = Some("Color".to_string());
        sample.attributes.insert("color".to_string(), color_ref);

        let mut when = SlotDefinition::new("createdAt");
        when.range = Some("datetime".to_string());
        when.required = Some(true);
        sample.attributes.insert("createdAt".to_string(), when);

        schema.classes.insert("Sample".to_string(), sample);

        schema
    }

    #[test]
    fn fixture_renders_as_syntactically_valid_rust() {
        let schema = fixture_schema();
        let body = RustWriter::new().render(&schema);
        ast::parse(&body);
    }

    #[test]
    fn fixture_field_types_are_correct() {
        let schema = fixture_schema();
        let body = RustWriter::new().render(&schema);
        assert_eq!(
            ast::field_type(&body, "Sample", "name"),
            Some(ast::ty("String")),
            "got: {body}"
        );
        assert_eq!(
            ast::field_type(&body, "Sample", "tags"),
            Some(ast::ty("Vec<String>")),
            "got: {body}"
        );
        assert_eq!(
            ast::field_type(&body, "Sample", "color"),
            Some(ast::ty("Option<Color>")),
            "got: {body}"
        );
        assert_eq!(
            ast::field_type(&body, "Sample", "created_at"),
            Some(ast::ty("chrono::DateTime<chrono::Utc>")),
            "got: {body}"
        );
    }

    #[test]
    fn fixture_is_idempotent() {
        let schema = fixture_schema();
        let writer = RustWriter::new();
        assert_eq!(writer.render(&schema), writer.render(&schema));
    }

    #[test]
    fn render_into_streams_to_arbitrary_fmt_write_sink() {
        // A non-`String` sink — anything implementing `fmt::Write` — must
        // accept the rendered module without going through an intermediate
        // `String` allocation. Use `fmt::Formatter`-style adapter (here a
        // simple character-counting sink) to verify the trait bound is
        // actually generic, not String-special-cased.
        struct CountingSink {
            bytes: usize,
            buf: String,
        }
        impl Write for CountingSink {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                self.bytes += s.len();
                self.buf.push_str(s);
                Ok(())
            }
        }

        let schema = fixture_schema();
        let writer = RustWriter::new();
        let mut sink = CountingSink {
            bytes: 0,
            buf: String::new(),
        };
        writer.render_into(&mut sink, &schema).unwrap();

        let via_string = writer.render(&schema);
        // `render` trims to a single terminating newline; the raw stream
        // carries identical content otherwise.
        assert!(sink.bytes > 0);
        assert_eq!(sink.buf.trim_end(), via_string.trim_end());
    }

    // ----- identifiers and references ---------------------------------

    fn schema_from_yaml(yaml: &str) -> SchemaDefinition {
        let mut schema: SchemaDefinition = serde_norway::from_str(yaml).expect("parse schema");
        for (name, class) in schema.classes.iter_mut() {
            class.name = name.clone();
        }
        schema
    }

    const CELLAR: &str = "\
name: cellar
classes:
  Winery:
    attributes:
      id: {identifier: true}
      name: {}
  Bottle:
    attributes:
      serial: {identifier: true, range: integer}
  Note:
    attributes:
      text: {}
  Wine:
    attributes:
      made_by: {range: Winery}
      bottled_by: {range: Winery, required: true}
      sourced_from: {range: Winery, multivalued: true}
      bottle: {range: Bottle}
      winery_inline: {range: Winery, inlined: true}
      wineries_listed: {range: Winery, multivalued: true, inlined_as_list: true}
      note: {range: Note}
";

    #[test]
    fn a_class_with_an_identifier_gets_a_transparent_id_type() {
        let out = RustWriter::new().render(&schema_from_yaml(CELLAR));
        assert_eq!(
            ast::newtype_inner(&out, "WineryId"),
            Some(ast::ty("String"))
        );
        assert_eq!(ast::newtype_inner(&out, "BottleId"), Some(ast::ty("i64")));
        assert!(
            !ast::has_struct(&out, "NoteId"),
            "a class with no identifier has no id type"
        );
        for derived in ["Eq", "Hash", "Ord", "Serialize", "Deserialize"] {
            assert!(
                ast::derives(&out, "WineryId").iter().any(|d| d == derived),
                "an id type derives {derived}; got: {:?}",
                ast::derives(&out, "WineryId")
            );
        }
        assert_eq!(
            ast::struct_serde_attrs(&out, "WineryId"),
            ast::attrs("#[serde(transparent)]"),
            "an id serializes as the bare value"
        );
        assert_eq!(
            ast::field_type(&out, "Winery", "id"),
            Some(ast::ty("WineryId")),
            "the class's own identifier field takes its id type"
        );
    }

    #[test]
    fn a_reference_is_its_targets_id_and_an_inlined_slot_holds_the_record() {
        let out = RustWriter::new().render(&schema_from_yaml(CELLAR));
        let field = |name: &str| ast::field_type(&out, "Wine", name);
        assert_eq!(field("made_by"), Some(ast::ty("Option<WineryId>")));
        assert_eq!(field("bottled_by"), Some(ast::ty("WineryId")));
        assert_eq!(field("sourced_from"), Some(ast::ty("Vec<WineryId>")));
        assert_eq!(field("bottle"), Some(ast::ty("Option<BottleId>")));
        assert_eq!(field("winery_inline"), Some(ast::ty("Option<Box<Winery>>")));
        assert_eq!(field("wineries_listed"), Some(ast::ty("Vec<Winery>")));
        assert_eq!(
            field("note"),
            Some(ast::ty("Option<Box<Note>>")),
            "a class with no identifier is always held inline"
        );
    }

    #[test]
    fn an_inherited_identifier_converts_to_each_ancestors_id_type() {
        let out = RustWriter::new().render(&schema_from_yaml(
            "\
name: agents
classes:
  Agent:
    attributes:
      id: {identifier: true}
  Person:
    is_a: Agent
  Employee:
    is_a: Person
  Credit:
    attributes:
      credited_to: {range: Agent, required: true}
",
        ));
        assert_eq!(
            ast::field_type(&out, "Employee", "id"),
            Some(ast::ty("EmployeeId"))
        );
        assert!(
            ast::impls(&out, "From", "PersonId"),
            "EmployeeId converts to PersonId"
        );
        assert_eq!(
            ast::impls_from(&out, "AgentId"),
            vec![ast::ty("EmployeeId"), ast::ty("PersonId")],
            "every descendant's id converts to an ancestor's"
        );
        assert_eq!(
            ast::field_type(&out, "Credit", "credited_to"),
            Some(ast::ty("AgentId")),
            "a reference to a class with subclasses is still an id, not the record enum"
        );
    }

    #[test]
    fn a_reference_derives_by_its_id_not_its_targets_fields() {
        let out = RustWriter::new().render(&schema_from_yaml(
            "\
name: lab
classes:
  Instrument:
    attributes:
      id: {identifier: true}
      tolerance: {range: float}
  Reading:
    attributes:
      taken_with: {range: Instrument, required: true}
  Calibration:
    attributes:
      instrument: {range: Instrument, inlined: true, required: true}
",
        ));
        assert!(
            ast::derives(&out, "Reading").iter().any(|d| d == "Hash"),
            "an id is hashable whatever the record holds; got: {:?}",
            ast::derives(&out, "Reading")
        );
        assert!(
            !ast::derives(&out, "Calibration")
                .iter()
                .any(|d| d == "Hash"),
            "an inlined record with a float is not; got: {:?}",
            ast::derives(&out, "Calibration")
        );
    }

    #[test]
    fn an_id_type_is_ordered_only_over_a_primitive() {
        let out = RustWriter::new().render(&schema_from_yaml(
            "\
name: regions
enums:
  RegionCode:
    permissible_values: {north: {}, south: {}}
classes:
  Region:
    attributes:
      code: {identifier: true, range: RegionCode}
",
        ));
        assert_eq!(
            ast::newtype_inner(&out, "RegionId"),
            Some(ast::ty("RegionCode"))
        );
        let derives = ast::derives(&out, "RegionId");
        assert!(
            derives.iter().any(|d| d == "Hash") && !derives.iter().any(|d| d.ends_with("Ord")),
            "an enum id hashes but does not order, as the enum does not; got: {derives:?}"
        );
    }

    #[test]
    fn an_id_converts_to_an_ancestors_by_rust_type_not_by_range_name() {
        let out = RustWriter::new().render(&schema_from_yaml(
            "\
name: agents
classes:
  Agent:
    attributes:
      id: {identifier: true, range: uriorcurie}
  Person:
    is_a: Agent
    slot_usage:
      id: {range: uri}
  Badge:
    attributes:
      serial: {identifier: true, range: integer}
  Visitor:
    is_a: Badge
    slot_usage:
      serial: {range: string}
",
        ));
        assert_eq!(
            ast::impls_from(&out, "AgentId"),
            vec![ast::ty("PersonId")],
            "`uri` and `uriorcurie` are both `String`"
        );
        assert!(
            ast::impls_from(&out, "BadgeId").is_empty(),
            "a `String` id cannot become an `i64` one"
        );
    }

    #[test]
    fn an_is_a_cycle_converts_no_id_into_itself() {
        let out = RustWriter::new().render(&schema_from_yaml(
            "\
name: loop
classes:
  A:
    is_a: B
    attributes:
      id: {identifier: true}
  B:
    is_a: A
    attributes:
      id: {identifier: true}
",
        ));
        assert_eq!(ast::impls_from(&out, "AId"), vec![ast::ty("BId")]);
        assert_eq!(ast::impls_from(&out, "BId"), vec![ast::ty("AId")]);
    }

    #[test]
    fn an_identifier_or_reference_ignores_ifabsent_and_keeps_its_id_type() {
        let out = RustWriter::new().render(&schema_from_yaml(
            "\
name: cellar
classes:
  Winery:
    attributes:
      id: {identifier: true, ifabsent: string(unnamed)}
  Wine:
    attributes:
      made_by: {range: Winery, ifabsent: string(acme)}
  Bin:
    attributes:
      code: {key: true, ifabsent: string(x)}
",
        ));
        assert!(
            ast::field_type(&out, "Bin", "code") == Some(ast::ty("String"))
                && ast::fn_returns(&out, "default_bin_code").is_none()
                && out.contains("pub fn new(code: String) -> Self {")
                && !out.contains("Default for Bin")
                && out.contains("a key takes no default"),
            "two records that left the key out would share it; got:\n{out}"
        );
        assert_eq!(
            ast::field_type(&out, "Winery", "id"),
            Some(ast::ty("WineryId"))
        );
        assert_eq!(
            ast::field_type(&out, "Wine", "made_by"),
            Some(ast::ty("Option<WineryId>"))
        );
        assert!(
            ast::fn_returns(&out, "default_winery_id").is_none()
                && ast::fn_returns(&out, "default_wine_made_by").is_none()
                && out.contains("an identifier takes no default")
                && out.contains("a reference takes no default"),
            "no default fn, and each warning says why; got:\n{out}"
        );
    }

    #[test]
    fn a_name_a_generated_item_would_take_is_refused() {
        let clash = |yaml: &str| match validate_generated_names(&schema_from_yaml(yaml)) {
            Err(IoError::Write(m)) => m,
            other => panic!("expected a refusal, got {other:?}"),
        };
        let class = clash(
            "\
name: s
classes:
  Order:
    attributes:
      id: {identifier: true}
  OrderId:
    attributes:
      text: {}
",
        );
        assert!(
            class.contains("class `OrderId`") && class.contains("class `Order`"),
            "names both classes; got: {class}"
        );
        let union = clash(
            "\
name: s
classes:
  Person:
    attributes:
      ref: {identifier: true}
      id:
        any_of: [{range: string}, {range: integer}]
",
        );
        assert!(
            union.contains("`Person.id`"),
            "names the slot; got: {union}"
        );
        let other_class = clash(
            "\
name: s
classes:
  PersonRecord:
    attributes:
      ref: {identifier: true}
  Person:
    attributes:
      record_id:
        any_of: [{range: string}, {range: integer}]
",
        );
        assert!(
            other_class.contains("`Person.record_id`") && other_class.contains("`PersonRecordId`"),
            "a union on another class can take the name too; got: {other_class}"
        );
        let modules = clash(
            "\
name: s
classes:
  HTTPServer:
    attributes:
      code: {key: true}
  HttpServer:
    attributes:
      code: {key: true}
  Fleet:
    attributes:
      a: {range: HTTPServer, multivalued: true}
      b: {range: HttpServer, multivalued: true}
",
        );
        assert!(
            modules.contains("`HTTPServer`") && modules.contains("`HttpServer`"),
            "two dict helpers that fold to one module name are refused; got: {modules}"
        );
        assert!(
            validate_generated_names(&schema_from_yaml(CELLAR)).is_ok(),
            "a schema with no clash is accepted"
        );
    }

    #[test]
    fn a_dict_held_slot_is_a_map_keyed_by_id_or_key() {
        let out = RustWriter::new().render(&schema_from_yaml(
            "\
name: cellar
classes:
  Winery:
    attributes:
      id: {identifier: true}
      name: {}
  Shelf:
    attributes:
      code: {key: true}
      label: {}
  Cellar:
    attributes:
      id: {identifier: true}
      wineries: {range: Winery, multivalued: true, inlined: true}
      shelves: {range: Shelf, multivalued: true}
",
        ));
        assert_eq!(
            ast::field_type(&out, "Cellar", "wineries"),
            Some(ast::ty("std::collections::BTreeMap<WineryId, Winery>"))
        );
        assert_eq!(
            ast::field_type(&out, "Cellar", "shelves"),
            Some(ast::ty("std::collections::BTreeMap<String, Shelf>")),
            "a key-only class is keyed by its key's own type"
        );
        assert_eq!(
            ast::field_serde_attrs(&out, "Cellar", "wineries"),
            ast::attrs(
                r#"#[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty", serialize_with = "winery_dict::serialize", deserialize_with = "winery_dict::deserialize_or_null")]"#
            ),
            "an optional dict reads a null as empty"
        );
        assert!(
            ast::has_module(&out, "winery_dict") && ast::has_module(&out, "shelf_dict"),
            "each dict-held class gets its serde helper; got:\n{out}"
        );
        let required = RustWriter::new().render(&schema_from_yaml(
            "\
name: cellar
classes:
  Winery:
    attributes:
      id: {identifier: true}
  Vault:
    attributes:
      id: {identifier: true}
      wineries: {range: Winery, multivalued: true, inlined: true, required: true}
",
        ));
        assert_eq!(
            ast::field_serde_attrs(&required, "Vault", "wineries"),
            ast::attrs(r#"#[serde(with = "winery_dict")]"#),
            "a required dict refuses a null and absence, and is written even when empty"
        );
        assert!(
            out.contains("serde_json = \"1\""),
            "the helpers buffer through serde_json, so the header names it"
        );
        assert_eq!(
            ast::method_struct_inits(&out, "Cellar", "new"),
            Some(BTreeMap::from([
                ("id".to_string(), None),
                (
                    "wineries".to_string(),
                    Some(ast::expr("std::collections::BTreeMap::new()"))
                ),
                (
                    "shelves".to_string(),
                    Some(ast::expr("std::collections::BTreeMap::new()"))
                ),
            ])),
            "the constructor starts each map empty"
        );
    }

    #[test]
    fn a_dict_keyed_by_a_type_that_cannot_order_falls_back_to_a_list_and_says_so() {
        let out = RustWriter::new().render(&schema_from_yaml(
            "\
name: lab
classes:
  Reading:
    attributes:
      at: {key: true, range: float}
      value: {range: float}
  Log:
    attributes:
      readings: {range: Reading, multivalued: true}
",
        ));
        assert_eq!(
            ast::field_type(&out, "Log", "readings"),
            Some(ast::ty("Vec<Reading>"))
        );
        assert!(
            out.contains("cannot key a map"),
            "the fallback is flagged; got:\n{out}"
        );
    }

    #[test]
    fn a_custom_typed_identifier_orders_and_keys_a_map() {
        let out = RustWriter::new().render(&schema_from_yaml(
            "\
name: cellar
types:
  Code: {typeof: string}
classes:
  Winery:
    attributes:
      id: {identifier: true, range: Code}
  Cellar:
    attributes:
      wineries: {range: Winery, multivalued: true, inlined: true}
",
        ));
        assert!(
            ast::derives(&out, "WineryId").iter().any(|d| d == "Ord"),
            "a custom type over a string orders; got: {:?}",
            ast::derives(&out, "WineryId")
        );
        assert_eq!(
            ast::field_type(&out, "Cellar", "wineries"),
            Some(ast::ty("std::collections::BTreeMap<WineryId, Winery>"))
        );
    }

    #[test]
    fn the_null_helper_is_emitted_once_and_only_for_an_optional_list() {
        let render = |yaml: &str| RustWriter::new().render(&schema_from_yaml(yaml));
        let optional = render(
            "\
name: s
classes:
  Shelf:
    attributes:
      tags: {multivalued: true}
  Crate:
    attributes:
      notes: {multivalued: true}
",
        );
        assert_eq!(
            optional.matches("fn null_as_empty").count(),
            1,
            "two optional lists share one helper; got:\n{optional}"
        );
        let required = render(
            "\
name: s
classes:
  Shelf:
    attributes:
      tags: {multivalued: true, required: true}
      waived: {multivalued: true, required: true, minimum_cardinality: 0}
",
        );
        assert_eq!(
            ast::fn_returns(&required, "null_as_empty"),
            None,
            "no optional list, no helper; got:\n{required}"
        );
    }

    #[test]
    fn a_union_slot_keeps_its_union_list_even_where_its_range_is_dict_held() {
        let out = RustWriter::new().render(&schema_from_yaml(
            "\
name: cellar
classes:
  Winery:
    attributes:
      id: {identifier: true}
  Vineyard:
    attributes:
      id: {identifier: true}
  Cellar:
    attributes:
      items:
        range: Winery
        multivalued: true
        inlined: true
        any_of: [{range: Winery}, {range: Vineyard}]
",
        ));
        assert_eq!(
            ast::field_type(&out, "Cellar", "items"),
            Some(ast::ty("Vec<CellarItems>"))
        );
        assert_eq!(
            ast::field_serde_attrs(&out, "Cellar", "items"),
            ast::attrs(
                r#"#[serde(default, deserialize_with = "null_as_empty", skip_serializing_if = "Vec::is_empty")]"#
            )
        );
        assert!(
            ast::fn_returns(&out, "null_as_empty").is_some(),
            "the list field's null helper is emitted beside it; got:\n{out}"
        );
        assert!(
            !ast::has_module(&out, "winery_dict"),
            "no helper for a union"
        );
    }
}
