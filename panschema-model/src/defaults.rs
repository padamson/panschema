//! The default a slot's `ifabsent` states, read as LinkML reads it: the
//! slot's range decides the value's type, and the name of the form it is
//! written in (`int(...)`) decides nothing.

use std::fmt;

use crate::linkml::{EnumDefinition, SchemaDefinition, SlotDefinition};
use crate::primitives;
use crate::rules::permitted_value_key;

/// One value a slot's `ifabsent` states. A multivalued slot's default is a
/// list holding it alone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DefaultValue<'a> {
    /// Text, at a string, a URI, or another range that holds it.
    Text(&'a str),
    /// A date, a time, or both, as its range spells one.
    Temporal(&'a str),
    /// A whole number.
    Integer(i64),
    /// A finite number.
    Number(f64),
    /// A decimal number, as written, since a float would round it. It parses
    /// as a finite `f64`.
    Decimal(&'a str),
    /// A boolean.
    Boolean(bool),
    /// The text of a permissible value of the slot's enum.
    PermissibleValue(&'a str),
}

/// Why a slot's `ifabsent` gives it no default. Displays as a clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NoDefault {
    /// Every record that left the identifier out would share it.
    Identifier,
    /// Every record that left the key out would share it.
    Key,
    /// The slot's `any_of` leaves open which type the text is.
    Union,
    /// The slot holds a record or a reference to one.
    Class,
    /// LinkML computes the value (`class_curie`, `bnode`).
    Computed,
    /// A parenthesis or quote inside the value could end it early.
    Unclear,
    /// The text is no value of the slot's range.
    OutOfRange,
}

impl fmt::Display for NoDefault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Identifier => "an identifier takes no default",
            Self::Key => "a key takes no default",
            Self::Union => "a union takes no default",
            Self::Class => "a record or a reference takes no default",
            Self::Computed => "a computed value gives no default",
            Self::Unclear => "its value holds a parenthesis or quote that could end it",
            Self::OutOfRange => "it gives no default the slot's range can hold",
        })
    }
}

/// The default `slot` states, or why its `ifabsent` gives none; `None` when
/// it has no `ifabsent`, or an empty one, which LinkML reads as none.
///
/// ```
/// use panschema_model::defaults::{DefaultValue, slot_default};
/// use panschema_model::linkml::{SchemaDefinition, SlotDefinition};
///
/// let schema = SchemaDefinition::new("depots");
/// let mut slot = SlotDefinition::new("weight");
/// slot.range = Some("float".to_string());
/// slot.ifabsent = Some("int(3)".to_string());
/// assert_eq!(
///     slot_default(&slot, &schema),
///     Some(Ok(DefaultValue::Number(3.0)))
/// );
/// ```
pub fn slot_default<'a>(
    slot: &'a SlotDefinition,
    schema: &'a SchemaDefinition,
) -> Option<Result<DefaultValue<'a>, NoDefault>> {
    let ifabsent = slot.ifabsent.as_deref()?.trim();
    if ifabsent.is_empty() {
        return None;
    }
    let range = slot.range.as_deref().unwrap_or("string");
    Some(if slot.identifier {
        Err(NoDefault::Identifier)
    } else if slot.key {
        Err(NoDefault::Key)
    } else if !slot.any_of.is_empty() {
        Err(NoDefault::Union)
    // Before any built-in of the same name: `linkml_resolve::holding` goes
    // by the class, so the slot holds its records.
    } else if schema.classes.contains_key(range) {
        Err(NoDefault::Class)
    } else {
        value_of(ifabsent, range, schema)
    })
}

fn value_of<'a>(
    ifabsent: &'a str,
    range: &str,
    schema: &'a SchemaDefinition,
) -> Result<DefaultValue<'a>, NoDefault> {
    let text = stated_text(ifabsent).ok_or(NoDefault::Unclear)?;
    let value = match primitives::range_primitive(schema, range) {
        None => schema
            .enums
            .get(range)
            .and_then(|enum_def| permissible_text(enum_def, text))
            .map(DefaultValue::PermissibleValue),
        Some("integer") => whole_number(text).map(DefaultValue::Integer),
        Some(primitive @ ("float" | "double" | "decimal")) => text
            .parse()
            .ok()
            .filter(|n: &f64| n.is_finite())
            .map(|n| match primitive {
                "decimal" => DefaultValue::Decimal(text),
                _ => DefaultValue::Number(n),
            }),
        Some("boolean") => match text {
            "true" | "True" => Some(DefaultValue::Boolean(true)),
            "false" | "False" => Some(DefaultValue::Boolean(false)),
            _ => None,
        },
        Some(primitive @ ("date" | "datetime" | "time")) => {
            is_temporal(primitive, text).then_some(DefaultValue::Temporal(text))
        }
        Some("date_or_datetime") => (is_temporal("date", text) || is_temporal("datetime", text))
            .then_some(DefaultValue::Temporal(text)),
        Some(_) if COMPUTED.contains(&ifabsent) => return Err(NoDefault::Computed),
        Some(_) => Some(DefaultValue::Text(text)),
    };
    value.ok_or(NoDefault::OutOfRange)
}

/// The bare `ifabsent` forms LinkML computes a value for, rather than
/// reading as text.
const COMPUTED: [&str; 7] = [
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
fn stated_text(ifabsent: &str) -> Option<&str> {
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
fn whole_number(text: &str) -> Option<i64> {
    let whole = match text.split_once('.') {
        Some((whole, fraction)) if fraction.bytes().all(|b| b == b'0') => whole,
        _ => text,
    };
    whole.parse().ok()
}

/// Whether `text` spells a value of the temporal `primitive` that LinkML can
/// hold: a day the calendar has, with no zone on a plain date, and an hour
/// before 24, which XSD also lets midnight be written as.
fn is_temporal(primitive: &str, text: &str) -> bool {
    let scalar = crate::instances::ScalarValue::String(text.to_string());
    let (day, time) = match primitive {
        "time" => (None, Some(text)),
        _ => match text.split_once('T') {
            Some((day, time)) => (Some(day), Some(time)),
            None => (Some(text), None),
        },
    };
    primitives::typed_lexical(primitive, &scalar).is_some()
        && day.is_none_or(is_calendar_day)
        && time.is_none_or(|time| !time.starts_with("24"))
}

/// Whether `text` is the `YYYY-MM-DD` of a day that exists.
fn is_calendar_day(text: &str) -> bool {
    let fields: Vec<&str> = text.split('-').collect();
    let [year, month, day] = fields[..] else {
        return false;
    };
    let (Ok(y), Ok(m), Ok(d)) = (year.parse::<u32>(), month.parse(), day.parse::<u32>()) else {
        return false;
    };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    year.len() == 4 && y > 0 && d <= days
}

/// The text of the permissible value `text` names, by its text or its key.
fn permissible_text<'a>(enum_def: &'a EnumDefinition, text: &str) -> Option<&'a str> {
    let key = permitted_value_key(enum_def, text)?;
    Some(enum_def.permissible_values.get(key)?.text_or(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a slot with the YAML body `slot` takes from its `ifabsent`.
    fn with_default_of(
        slot: &str,
        check: impl FnOnce(Option<Result<DefaultValue<'_>, NoDefault>>),
    ) {
        let schema: SchemaDefinition = serde_norway::from_str(
            "\
name: depots
types:
  Score: {typeof: integer}
  Clock: {typeof: time}
enums:
  Stage:
    permissible_values:
      planned: {}
      moving: {text: in-transit}
  date: {permissible_values: {soon: {}}}
classes:
  Depot: {attributes: {id: {identifier: true}}}
  Crate: {}
  time: {}
",
        )
        .unwrap();
        let slot: SlotDefinition =
            serde_norway::from_str(&format!("{{name: held, {slot}}}")).unwrap();
        check(slot_default(&slot, &schema));
    }

    #[test]
    fn the_range_reads_the_text_whatever_form_it_is_in() {
        use DefaultValue::*;
        for (slot, value) in [
            ("range: float, ifabsent: int(3)", Number(3.0)),
            ("range: float, ifabsent: '2.5'", Number(2.5)),
            ("range: double, ifabsent: float(.5)", Number(0.5)),
            ("range: decimal, ifabsent: decimal(1.50)", Decimal("1.50")),
            ("range: integer, ifabsent: string(7)", Integer(7)),
            ("range: int, ifabsent: int(-7)", Integer(-7)),
            ("range: integer, ifabsent: float(3.0)", Integer(3)),
            (
                "range: integer, ifabsent: float(9007199254740993.0)",
                Integer(9007199254740993),
            ),
            ("range: Score, ifabsent: string(3)", Integer(3)),
            ("range: boolean, ifabsent: string(true)", Boolean(true)),
            ("range: boolean, ifabsent: 'True'", Boolean(true)),
            ("range: boolean, ifabsent: boolean(false)", Boolean(false)),
            ("range: boolean, ifabsent: boolean(False)", Boolean(false)),
            ("ifabsent: plain", Text("plain")),
            ("ifabsent: ' string( plain ) '", Text("plain")),
            ("range: string, ifabsent: 'true'", Text("true")),
            ("range: string, ifabsent: my_form(a)", Text("a")),
            ("range: string, ifabsent: '\"a\"'", Text("a")),
            ("range: string, ifabsent: string()", Text("")),
            ("range: string, ifabsent: (a)", Text("(a)")),
            ("range: string, ifabsent: see (a)", Text("see (a)")),
            ("range: string, ifabsent: 'string(\"a\")'", Text("a")),
            ("range: string, ifabsent: \"string('a')\"", Text("a")),
            ("range: string, ifabsent: 'string(\"a)'", Text("\"a")),
            ("range: string, ifabsent: 'string(a\"b)'", Text("a\"b")),
            ("range: string, ifabsent: string(bnode)", Text("bnode")),
            ("range: curie, ifabsent: curie(ex:a)", Text("ex:a")),
            ("range: jsonpointer, ifabsent: string(/a)", Text("/a")),
            (
                "range: Stage, ifabsent: Phase(planned)",
                PermissibleValue("planned"),
            ),
            (
                "range: Stage, ifabsent: in-transit",
                PermissibleValue("in-transit"),
            ),
            (
                "range: Stage, ifabsent: moving",
                PermissibleValue("in-transit"),
            ),
            (
                "range: Stage, multivalued: true, ifabsent: planned",
                PermissibleValue("planned"),
            ),
            (
                "range: date, ifabsent: string(2020-01-02)",
                Temporal("2020-01-02"),
            ),
            (
                "range: date, ifabsent: date(2020-02-29)",
                Temporal("2020-02-29"),
            ),
            (
                "range: date, ifabsent: date(2000-02-29)",
                Temporal("2000-02-29"),
            ),
            (
                "range: date, ifabsent: date(2020-12-31)",
                Temporal("2020-12-31"),
            ),
            (
                "range: Clock, ifabsent: 'time(03:04:05)'",
                Temporal("03:04:05"),
            ),
            (
                "range: Clock, ifabsent: 'time(23:59:59)'",
                Temporal("23:59:59"),
            ),
            (
                "range: date, ifabsent: date(0001-01-01)",
                Temporal("0001-01-01"),
            ),
            (
                "range: datetime, ifabsent: 'datetime(2020-01-02T03:04:05Z)'",
                Temporal("2020-01-02T03:04:05Z"),
            ),
            (
                "range: date_or_datetime, ifabsent: date(2020-01-02)",
                Temporal("2020-01-02"),
            ),
            (
                "range: date_or_datetime, ifabsent: 'date(2020-01-02T03:04:05Z)'",
                Temporal("2020-01-02T03:04:05Z"),
            ),
        ] {
            with_default_of(slot, |read| assert_eq!(read, Some(Ok(value)), "`{slot}`"));
        }
    }

    #[test]
    fn an_ifabsent_that_gives_no_default_says_why() {
        use NoDefault::*;
        for (slot, why) in [
            ("identifier: true, ifabsent: string(x)", Identifier),
            ("key: true, ifabsent: string(x)", Key),
            (
                "range: string, any_of: [{range: string}, {range: integer}], ifabsent: int(3)",
                Union,
            ),
            ("range: Depot, ifabsent: string(d1)", Class),
            ("range: Crate, ifabsent: string(c1)", Class),
            // A class outranks the built-in its name also names.
            ("range: time, ifabsent: 'time(03:04:05)'", Class),
            ("ifabsent: class_curie", Computed),
            ("ifabsent: bnode", Computed),
            ("ifabsent: default_range", Computed),
            ("range: uri, ifabsent: class_uri", Computed),
            ("ifabsent: f(x) and g(y)", Unclear),
            ("ifabsent: string(a(b))", Unclear),
            ("ifabsent: '\"a\" or \"b\"'", Unclear),
            ("range: integer, ifabsent: string(big)", OutOfRange),
            ("range: integer, ifabsent: float(2.5)", OutOfRange),
            ("range: integer, ifabsent: class_curie", OutOfRange),
            ("range: float, ifabsent: float(inf)", OutOfRange),
            ("range: boolean, ifabsent: int(1)", OutOfRange),
            ("range: Stage, ifabsent: string(shipped)", OutOfRange),
            ("range: integer, ifabsent: float(1e3)", OutOfRange),
            (
                "range: integer, ifabsent: float(4503599627370497.4)",
                OutOfRange,
            ),
            ("range: decimal, ifabsent: decimal(big)", OutOfRange),
            ("range: date, ifabsent: date(soon)", OutOfRange),
            ("range: date, ifabsent: date(2020-02-30)", OutOfRange),
            ("range: date, ifabsent: date(2021-02-29)", OutOfRange),
            ("range: date, ifabsent: date(1900-02-29)", OutOfRange),
            ("range: date, ifabsent: date(2020-04-31)", OutOfRange),
            ("range: date, ifabsent: date(2020-01-02Z)", OutOfRange),
            ("range: date, ifabsent: date(12020-01-02)", OutOfRange),
            ("range: datetime, ifabsent: date(2020-01-02)", OutOfRange),
            (
                "range: datetime, ifabsent: 'datetime(2020-02-30T03:04:05Z)'",
                OutOfRange,
            ),
            ("range: Clock, ifabsent: time(soon)", OutOfRange),
            ("range: Clock, ifabsent: 'time(24:00:00)'", OutOfRange),
            (
                "range: datetime, ifabsent: 'datetime(2020-01-02T24:00:00)'",
                OutOfRange,
            ),
            (
                "range: date_or_datetime, ifabsent: 'datetime(2020-01-02T24:30:00)'",
                OutOfRange,
            ),
            ("range: date, ifabsent: date(0000-01-01)", OutOfRange),
            ("range: Stage, ifabsent: string()", OutOfRange),
            (
                "range: date_or_datetime, ifabsent: string(soon)",
                OutOfRange,
            ),
            ("range: Nowhere, ifabsent: string(x)", OutOfRange),
        ] {
            with_default_of(slot, |read| assert_eq!(read, Some(Err(why)), "`{slot}`"));
        }
    }

    #[test]
    fn no_ifabsent_or_an_empty_one_states_no_default() {
        for slot in ["range: string", "ifabsent: ''", "ifabsent: ' '"] {
            with_default_of(slot, |read| assert_eq!(read, None, "`{slot}`"));
        }
    }
}
