//! The LinkML built-in primitive types, their common aliases, and their XSD
//! mappings — one shared table so every writer (RDF/OWL, SHACL, Postgres,
//! Rust) and the dangling-reference diagnostic agree on what a "primitive"
//! is and how an alias like `int`/`bool`/`str` canonicalizes.

/// Canonicalize a range name to its LinkML built-in primitive, resolving the
/// common aliases (`int`→`integer`, `bool`→`boolean`, `str`→`string`).
/// Returns `None` when `name` is not a built-in primitive — it's a class,
/// enum, `types:` entry, or a typo — so callers can guard instead of
/// fabricating output for it.
pub fn canonical_primitive(name: &str) -> Option<&'static str> {
    Some(match name {
        "string" | "str" => "string",
        "integer" | "int" => "integer",
        "boolean" | "bool" => "boolean",
        "float" => "float",
        "double" => "double",
        "decimal" => "decimal",
        "time" => "time",
        "date" => "date",
        "datetime" => "datetime",
        "date_or_datetime" => "date_or_datetime",
        "uriorcurie" => "uriorcurie",
        "curie" => "curie",
        "uri" => "uri",
        "ncname" => "ncname",
        "objectidentifier" => "objectidentifier",
        "nodeidentifier" => "nodeidentifier",
        "jsonpointer" => "jsonpointer",
        "jsonpath" => "jsonpath",
        "sparqlpath" => "sparqlpath",
        _ => return None,
    })
}

/// The XSD namespace, which a type's `uri` may name with the `xsd:` prefix
/// whether or not the schema declares it.
pub const XSD_NS: &str = "http://www.w3.org/2001/XMLSchema#";
/// The RDF namespace.
pub const RDF_NS: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
/// The RDFS namespace.
pub const RDFS_NS: &str = "http://www.w3.org/2000/01/rdf-schema#";
/// The OWL namespace.
pub const OWL_NS: &str = "http://www.w3.org/2002/07/owl#";

/// Whether `iri` is a term of RDF, RDFS, OWL, or XSD, which a schema may
/// use but OWL 2 DL forbids it to define (`rdf:langString`, `rdfs:label`).
pub fn in_builtin_vocabulary(iri: &str) -> bool {
    [RDF_NS, RDFS_NS, OWL_NS, XSD_NS]
        .iter()
        .any(|namespace| iri.starts_with(namespace))
}

/// Whether OWL 2 lets the XSD datatype at `iri` take `xsd:pattern`: its
/// string datatypes and `xsd:anyURI` alone.
pub fn xsd_takes_pattern(iri: &str) -> bool {
    matches!(
        iri.strip_prefix(XSD_NS),
        Some("string" | "normalizedString" | "token" | "NCName" | "anyURI")
    )
}

/// The XSD regular expression matching a whole string exactly where the
/// LinkML `pattern` finds a match in it, as LinkML's validator searches.
/// XSD anchors a pattern at both ends and reads `^` and `$` as plain
/// characters, so an anchor the pattern states is dropped and an end it
/// leaves open takes `.*`, branch by branch. `None` for a pattern XSD has no
/// form for: a group modifier (`(?`), a word boundary or other letter
/// escape XSD lacks, a back-reference, a lazy quantifier, or an anchor
/// anywhere but a branch's ends.
pub fn xsd_pattern(pattern: &str) -> Option<String> {
    #[derive(Default)]
    struct Branch {
        body: String,
        from_start: bool,
        to_end: bool,
    }
    let mut branches = vec![Branch::default()];
    let mut chars = pattern.chars();
    let mut in_class = false;
    let mut depth = 0usize;
    while let Some(c) = chars.next() {
        let branch = branches.last_mut().expect("at least one branch");
        if c == '\\' {
            let escaped = chars.next()?;
            match escaped {
                'n' | 'r' | 't' | '\\' | '|' | '.' | '?' | '*' | '+' | '(' | ')' | '{' | '}'
                | '-' | '[' | ']' | '^' | 'd' | 'D' | 's' | 'S' | 'w' | 'W' => {
                    branch.body.push('\\');
                    branch.body.push(escaped);
                }
                // Python escapes any punctuation; XSD only its own metacharacters.
                _ if !escaped.is_alphanumeric() => branch.body.push(escaped),
                _ => return None,
            }
            continue;
        }
        if in_class {
            match c {
                '[' => return None,
                ']' => in_class = false,
                _ => {}
            }
            branch.body.push(c);
            continue;
        }
        match c {
            '[' => {
                in_class = true;
                branch.body.push('[');
                for (opener, written) in [('^', "^"), (']', "\\]")] {
                    if let Some(rest) = chars.as_str().strip_prefix(opener) {
                        branch.body.push_str(written);
                        chars = rest.chars();
                    }
                }
            }
            '(' => {
                if chars.as_str().starts_with('?') {
                    return None;
                }
                depth += 1;
                branch.body.push('(');
            }
            ')' => {
                depth = depth.checked_sub(1)?;
                branch.body.push(')');
            }
            '|' if depth == 0 => branches.push(Branch::default()),
            '^' if branch.body.is_empty() && !branch.from_start => {
                branch.from_start = true;
            }
            '$' if depth == 0 && matches!(chars.clone().next(), None | Some('|')) => {
                branch.to_end = true;
            }
            '^' | '$' => return None,
            '*' | '+' | '?' => {
                if chars.as_str().starts_with(['?', '+']) {
                    return None;
                }
                branch.body.push(c);
            }
            '{' => {
                let rest = chars.as_str();
                let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
                let quantifier = rest.split_once('}').filter(|(inside, _)| {
                    let (low, high) = inside.split_once(',').unwrap_or((inside, "0"));
                    digits(low) && digits(high) && !(low.is_empty() && high.is_empty())
                });
                match quantifier {
                    Some((inside, after)) => {
                        branch.body.push('{');
                        // Python reads `{,n}` as `{0,n}`, which XSD spells out.
                        if inside.starts_with(',') {
                            branch.body.push('0');
                        }
                        branch.body.push_str(inside);
                        branch.body.push('}');
                        if after.starts_with(['?', '+']) {
                            return None;
                        }
                        chars = after.chars();
                    }
                    // Python reads a brace that opens no quantifier as itself.
                    None => branch.body.push_str("\\{"),
                }
            }
            '}' => branch.body.push_str("\\}"),
            _ => branch.body.push(c),
        }
    }
    if in_class || depth != 0 {
        return None;
    }
    Some(
        branches
            .into_iter()
            .map(|branch| {
                let open = |anchored: bool| if anchored { "" } else { ".*" };
                let to_end = branch.to_end || (branch.body.is_empty() && !branch.from_start);
                format!("{}{}{}", open(branch.from_start), branch.body, open(to_end))
            })
            .collect::<Vec<_>>()
            .join("|"),
    )
}

/// The LinkML `pattern` an `xsd:pattern` facet states: each top-level
/// branch anchored where XSD anchors it, except an end a `.*` leaves open,
/// with the `^` and `$` XSD reads as plain characters escaped, so it
/// inverts [`xsd_pattern`]. `None` for one using XSD syntax Python's
/// regular expressions lack (`\i`, `\c`, `\p{..}`, class subtraction).
pub fn linkml_pattern_of_xsd(xsd: &str) -> Option<String> {
    let mut branches = vec![String::new()];
    let mut chars = xsd.chars().peekable();
    let mut in_class = false;
    let mut depth = 0usize;
    while let Some(c) = chars.next() {
        let branch = branches.last_mut().expect("at least one branch");
        match c {
            '\\' => {
                let escaped = chars.next()?;
                if matches!(escaped, 'i' | 'I' | 'c' | 'C' | 'p' | 'P') {
                    return None;
                }
                branch.push('\\');
                branch.push(escaped);
                continue;
            }
            '-' if in_class && chars.peek() == Some(&'[') => return None,
            '[' => in_class = true,
            ']' => in_class = false,
            '(' if !in_class => depth += 1,
            ')' if !in_class => depth = depth.checked_sub(1)?,
            '|' if !in_class && depth == 0 => {
                branches.push(String::new());
                continue;
            }
            '^' | '$' if !in_class => branch.push('\\'),
            _ => {}
        }
        branch.push(c);
    }
    Some(
        branches
            .iter()
            .map(|branch| {
                let (from_start, body) = match branch.strip_prefix(".*") {
                    Some(rest) => (false, rest),
                    None => (true, branch.as_str()),
                };
                // A `.*` ends the branch unless its dot is escaped.
                let open_end = body
                    .strip_suffix(".*")
                    .filter(|rest| rest.chars().rev().take_while(|&c| c == '\\').count() % 2 == 0);
                format!(
                    "{}{}{}",
                    if from_start { "^" } else { "" },
                    open_end.unwrap_or(body),
                    if open_end.is_some() { "" } else { "$" }
                )
            })
            .collect::<Vec<_>>()
            .join("|"),
    )
}

/// The absolute XSD datatype IRI for a LinkML primitive range, or `None` when
/// `name` is not a built-in primitive. Callers emit no datatype for `None`
/// rather than fabricating a nonexistent `xsd:{name}` IRI (the finding behind
/// the earlier `xsd:DeploymentStatus` / `xsd:int` bugs).
pub fn xsd_datatype_iri(name: &str) -> Option<String> {
    xsd_datatype(name).map(str::to_string)
}

/// [`xsd_datatype_iri`] as the static it is: every IRI in this table is a
/// fixed, known-valid absolute IRI, so per-value callers need neither an
/// allocation nor an IRI re-validation.
pub fn xsd_datatype(name: &str) -> Option<&'static str> {
    Some(match canonical_primitive(name)? {
        "integer" => "http://www.w3.org/2001/XMLSchema#integer",
        "float" => "http://www.w3.org/2001/XMLSchema#float",
        "double" => "http://www.w3.org/2001/XMLSchema#double",
        "decimal" => "http://www.w3.org/2001/XMLSchema#decimal",
        "boolean" => "http://www.w3.org/2001/XMLSchema#boolean",
        "date" => "http://www.w3.org/2001/XMLSchema#date",
        "datetime" => "http://www.w3.org/2001/XMLSchema#dateTime",
        "time" => "http://www.w3.org/2001/XMLSchema#time",
        "uri" | "uriorcurie" => "http://www.w3.org/2001/XMLSchema#anyURI",
        "ncname" => "http://www.w3.org/2001/XMLSchema#NCName",
        // `string` and the remaining LinkML identifier types (`curie`,
        // `jsonpointer`, …) have no dedicated XSD datatype; `xsd:string` is
        // their canonical lexical space.
        _ => "http://www.w3.org/2001/XMLSchema#string",
    })
}

/// The lexical form a **conforming** value takes under `primitive`:
/// `Some` exactly when the value's kind matches it, the lexical form is
/// faithful in its datatype's lexical space, and the datatype's value space
/// can hold it. `None` for a value the datatype cannot stand behind (`5.7`
/// under `integer`, `NaN` under `decimal`, `tomorrow` under `date`, an
/// f32-overflowing value under `float`), so the caller keeps the authored
/// value-kind form: nothing vanishes, and the schema's shapes report the
/// mismatch visibly instead of a literal being minted ill-formed or
/// silently converted.
///
/// Lexical gates stop at the datatype's grammar (field ranges included);
/// calendar-level validity (a February 30th) is a validator concern, not a
/// serialization one.
pub fn typed_lexical<'a>(
    primitive: &str,
    scalar: &'a crate::instances::ScalarValue,
) -> Option<std::borrow::Cow<'a, str>> {
    use crate::instances::ScalarValue;
    use std::borrow::Cow;
    if !kind_matches(primitive, scalar) {
        return None;
    }
    let lexical: Cow<'a, str> = match (primitive, scalar) {
        // Rust's Display spells infinities `inf`, outside XSD's lexical
        // space; NaN's spellings coincide but takes this arm for the same
        // contract.
        ("float" | "double", ScalarValue::Float(f)) if !f.is_finite() => {
            Cow::Borrowed(if f.is_nan() {
                "NaN"
            } else if f.is_sign_positive() {
                "INF"
            } else {
                "-INF"
            })
        }
        // xsd:float's value space is single precision: a magnitude beyond
        // f32::MAX would be read back as INF by a conforming processor.
        ("float", ScalarValue::Float(f)) if f.abs() > f64::from(f32::MAX) => return None,
        // xsd:decimal has no lexical form for non-finite values at all.
        ("decimal", ScalarValue::Float(f)) if !f.is_finite() => return None,
        ("date", ScalarValue::String(s)) => is_xsd_date(s).then_some(Cow::Borrowed(s.as_str()))?,
        ("datetime", ScalarValue::String(s)) => {
            is_xsd_datetime(s).then_some(Cow::Borrowed(s.as_str()))?
        }
        ("time", ScalarValue::String(s)) => {
            is_xsd_time(strip_timezone(s)).then_some(Cow::Borrowed(s.as_str()))?
        }
        (_, ScalarValue::String(s)) => Cow::Borrowed(s.as_str()),
        // The plain spellings defer to the one shared scalar-to-text
        // conversion, so RDF lexical forms cannot drift from the spelling
        // every other surface shows for the same value. This includes the
        // integral float the kind gate admits under `integer`: Display
        // spells it without a fraction, so `"5.0"^^xsd:integer` cannot be
        // minted.
        _ => Cow::Owned(crate::instances::scalar_to_display(scalar)),
    };
    Some(lexical)
}

/// A scalar's kind with its indefinite article — `"an integer"`, `"a
/// string"` — for range-mismatch reports. One spelling for every surface,
/// so the validator's reports and ingestion's classification cannot drift
/// apart.
pub fn scalar_kind_phrase(scalar: &crate::instances::ScalarValue) -> &'static str {
    use crate::instances::ScalarValue;
    match scalar {
        ScalarValue::String(_) => "a string",
        ScalarValue::Integer(_) => "an integer",
        ScalarValue::Float(_) => "a float",
        ScalarValue::Boolean(_) => "a boolean",
    }
}

/// A noun with its indefinite article — "an integer", "a float". The
/// article follows the sound, not the letter: `uri` and `uriorcurie` open
/// with a consonant sound ("you-"), `ncname` with a vowel sound ("en-").
pub fn with_article(noun: &str) -> String {
    let vowel_sound = match noun {
        "uri" | "uriorcurie" => false,
        "ncname" => true,
        _ => matches!(noun.chars().next(), Some('a' | 'e' | 'i' | 'o' | 'u')),
    };
    if vowel_sound {
        format!("an {noun}")
    } else {
        format!("a {noun}")
    }
}

/// `s` without a trailing XSD timezone (`Z` or `±hh:mm`), for validating the
/// date/time fields it qualifies.
fn strip_timezone(s: &str) -> &str {
    if let Some(rest) = s.strip_suffix('Z') {
        return rest;
    }
    // `split_at_checked` also rejects a split that falls inside a
    // multi-byte character, which no timezone-carrying lexical form has.
    let Some((head, tz)) = s.len().checked_sub(6).and_then(|i| s.split_at_checked(i)) else {
        return s;
    };
    // A bare offset with nothing before it qualifies no value.
    if head.is_empty() {
        return s;
    }
    let bytes = tz.as_bytes();
    if (bytes[0] == b'+' || bytes[0] == b'-')
        && bytes[3] == b':'
        && digit_field(&tz[1..3], 0, 14).is_some()
        && digit_field(&tz[4..6], 0, 59).is_some()
    {
        return head;
    }
    s
}

/// An exactly-two-digit field parsed and range-checked, `None` otherwise.
fn digit_field(s: &str, min: u32, max: u32) -> Option<u32> {
    if s.len() != 2 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let v: u32 = s.parse().ok()?;
    (min..=max).contains(&v).then_some(v)
}

/// `(-)YYYY(+)-MM-DD`, month and day range-checked, optional timezone.
fn is_xsd_date(s: &str) -> bool {
    let s = strip_timezone(s);
    let s = s.strip_prefix('-').unwrap_or(s);
    let Some((year, rest)) = s.split_once('-') else {
        return false;
    };
    if year.len() < 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some((month, day)) = rest.split_once('-') else {
        return false;
    };
    digit_field(month, 1, 12).is_some() && digit_field(day, 1, 31).is_some()
}

/// `hh:mm:ss` with an optional `.fraction` (timezone already stripped by the
/// caller). Hour 24 is admitted per XSD's midnight spelling.
fn is_xsd_time(s: &str) -> bool {
    let mut fields = s.splitn(3, ':');
    let (Some(h), Some(m), Some(sec)) = (fields.next(), fields.next(), fields.next()) else {
        return false;
    };
    let (whole, fraction) = match sec.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (sec, None),
    };
    digit_field(h, 0, 24).is_some()
        && digit_field(m, 0, 59).is_some()
        && digit_field(whole, 0, 59).is_some()
        && fraction.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
}

/// `<date>T<time>`, with the timezone (if any) on the time half.
fn is_xsd_datetime(s: &str) -> bool {
    match s.split_once('T') {
        Some((date, time)) => {
            // The date half carries no timezone of its own, so validate it
            // verbatim; the time half may end in one.
            !date.ends_with('Z') && is_xsd_date(date) && is_xsd_time(strip_timezone(time))
        }
        None => false,
    }
}

/// The custom types `range` names and builds on, nearest first: the
/// `types:` entry it names, then each one up its `typeof` chain, stopping
/// at a built-in primitive, a name no type has, or a type already listed
/// (a cycle). Empty for a built-in primitive or a name no type has. Every
/// reading of a type walks this, so they agree on what a type builds on.
pub fn type_chain<'a>(
    schema: &'a crate::linkml::SchemaDefinition,
    range: &str,
) -> Vec<(&'a str, &'a crate::linkml::TypeDefinition)> {
    let mut chain: Vec<(&str, &crate::linkml::TypeDefinition)> = Vec::new();
    let mut current = Some(range);
    while let Some(name) = current
        && canonical_primitive(name).is_none()
        && let Some((name, type_def)) = schema.types.get_key_value(name)
        && !chain.iter().any(|(_, seen)| std::ptr::eq(*seen, type_def))
    {
        chain.push((name, type_def));
        current = type_def.typeof_.as_deref();
    }
    chain
}

/// The built-in primitive a range name ultimately denotes: the name itself
/// when it is a built-in scalar (aliases canonicalized), else the one a
/// custom `types:` entry reaches. That is the primitive the nearest `base`
/// stated up its `typeof` chain names ([`base_primitive`]), a string where
/// that `base` names no type LinkML knows, and, where no type on the chain
/// states one, the built-in the chain ends at. A root type that states no
/// `base` is a string. All as LinkML's validator reads a type, whatever
/// its `uri`. `None` for classes, enums, unknown names, a `typeof` naming
/// nothing, and cycles: a caller that enforces typing must skip rather
/// than guess.
pub fn effective_primitive(
    schema: &crate::linkml::SchemaDefinition,
    range: &str,
) -> Option<&'static str> {
    if let Some(primitive) = canonical_primitive(range) {
        return Some(primitive);
    }
    let chain = type_chain(schema, range);
    let (_, root) = *chain.last()?;
    if let Some(base) = chain
        .iter()
        .find_map(|(_, type_def)| type_def.base.as_deref())
    {
        return Some(base_primitive(base).unwrap_or("string"));
    }
    match root.typeof_.as_deref() {
        Some(parent) => canonical_primitive(parent),
        None => Some("string"),
    }
}

/// The primitive a range's values have: its own, or its custom type's.
/// `None` for a class or an enum, which outranks a `types:` entry of the
/// same name and which a built-in's name outranks.
pub fn range_primitive(
    schema: &crate::linkml::SchemaDefinition,
    range: &str,
) -> Option<&'static str> {
    if canonical_primitive(range).is_none()
        && (schema.classes.contains_key(range) || schema.enums.contains_key(range))
    {
        return None;
    }
    effective_primitive(schema, range)
}

/// The built-in primitive a type's `base` names: the Python type LinkML's
/// own types give as their `base` (`str`, `int`, `Bool`, `XSDDate`, ...),
/// or one of the other spellings LinkML's validator reads (`integer`,
/// `boolean`, `double`, `decimal`), in any case, as the validator matches
/// them. Python's `float` is a double. `None` for a name LinkML does not
/// know.
pub fn base_primitive(base: &str) -> Option<&'static str> {
    Some(match base.to_ascii_lowercase().as_str() {
        "str" | "identifier" => "string",
        "int" | "integer" => "integer",
        "bool" | "boolean" => "boolean",
        "float" | "double" => "double",
        "decimal" => "decimal",
        "xsdtime" => "time",
        "xsddate" => "date",
        "xsddatetime" => "datetime",
        "uriorcurie" => "uriorcurie",
        "uri" => "uri",
        "curie" => "curie",
        "ncname" => "ncname",
        "elementidentifier" => "objectidentifier",
        "nodeidentifier" => "nodeidentifier",
        _ => return None,
    })
}

/// The IRI a type's `uri` names: CURIE-expanded, with `xsd:` read as XSD's
/// namespace whether or not the schema binds it. `None` for a `uri` no
/// declared prefix expands.
pub fn expand_type_uri(schema: &crate::linkml::SchemaDefinition, uri: &str) -> Option<String> {
    crate::linkml_resolve::expand_curie(schema, uri).or_else(|| {
        uri.strip_prefix("xsd:")
            .map(|local| format!("{XSD_NS}{local}"))
    })
}

/// [`expand_type_uri`], else the `uri` as written.
pub fn type_uri_iri(schema: &crate::linkml::SchemaDefinition, uri: &str) -> String {
    expand_type_uri(schema, uri).unwrap_or_else(|| uri.to_string())
}

/// The LinkML primitive whose lexical space the XSD datatype at `iri` has
/// (`integer` for `xsd:nonNegativeInteger`), for a datatype panschema can
/// check a value against.
pub fn primitive_of_xsd(iri: &str) -> Option<&'static str> {
    xsd_datatype_named(iri.strip_prefix(XSD_NS)?).map(|datatype| datatype.primitive)
}

/// The type an OWL datatype reads back as ([`type_of_datatype`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeOfDatatype {
    /// The primitive the type's values have.
    pub primitive: &'static str,
    /// The type's `uri`.
    pub uri: String,
    /// The datatype's IRI, where `uri` names another.
    pub definition_uri: Option<String>,
}

/// The type read back from an OWL datatype at `own_iri` equal to (or
/// restricting) the XSD datatype `on_datatype`: the inverse of
/// [`LiteralType::of`] and [`crate::linkml_resolve::type_iri_string`]. The
/// type keeps its own IRI as its `uri` where `on_datatype` is its
/// primitive's own datatype. Where that is narrower
/// (`xsd:nonNegativeInteger`), its `uri` names `on_datatype`, since a
/// LinkML type has one `uri`, and its `definition_uri` keeps its own IRI.
/// `None` for a datatype panschema cannot check a value against.
pub fn type_of_datatype(own_iri: &str, on_datatype: &str) -> Option<TypeOfDatatype> {
    let primitive = primitive_of_xsd(on_datatype)?;
    let (uri, definition_uri) = if xsd_datatype(primitive) == Some(on_datatype) {
        (own_iri, None)
    } else {
        (on_datatype, Some(own_iri.to_string()))
    };
    Some(TypeOfDatatype {
        primitive,
        uri: uri.to_string(),
        definition_uri,
    })
}

/// How a value under a range is written as a typed literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiteralType {
    /// The built-in primitive the range reaches, whose kind a value has.
    pub primitive: &'static str,
    /// The XSD datatype the literal carries.
    pub datatype: &'static str,
    /// The datatype a type's `uri` states, which a value has to fit as
    /// well as its primitive.
    stated: Option<XsdDatatype>,
}

impl LiteralType {
    /// The literal type of `range`: the primitive it reaches
    /// ([`effective_primitive`]), and for its datatype the nearest `uri` up
    /// the type's `typeof` chain that names an XSD datatype panschema can
    /// check a value against, else the primitive's own. A `uri` outside
    /// XSD does not type a literal: no SPARQL or SHACL engine can order or
    /// compare a literal of a datatype it does not know, so the value keeps
    /// the XSD datatype it has. `None` for a range that reaches no
    /// primitive.
    pub fn of(schema: &crate::linkml::SchemaDefinition, range: &str) -> Option<Self> {
        let primitive = effective_primitive(schema, range)?;
        let stated = type_chain(schema, range)
            .into_iter()
            .find_map(|(_, type_def)| {
                xsd_datatype_named(
                    type_uri_iri(schema, type_def.uri.as_deref()?).strip_prefix(XSD_NS)?,
                )
            });
        Some(Self {
            primitive,
            datatype: stated.map_or_else(|| xsd_datatype(primitive), |stated| Some(stated.iri))?,
            stated,
        })
    }

    /// Whether OWL 2 lets this literal type's datatype take `xsd:pattern`
    /// ([`xsd_takes_pattern`]).
    pub fn takes_pattern(&self) -> bool {
        xsd_takes_pattern(self.datatype)
    }

    /// The lexical form a **conforming** value takes as a literal of this
    /// type: its primitive's ([`typed_lexical`]), where that form is also
    /// one the stated datatype holds. `None` for a value the datatype
    /// cannot stand behind (`tomorrow` under a string type whose `uri` is
    /// `xsd:dateTime`, `-1` under `xsd:nonNegativeInteger`), so the caller
    /// keeps the authored form and no ill-typed literal is minted.
    pub fn lexical<'a>(
        &self,
        scalar: &'a crate::instances::ScalarValue,
    ) -> Option<std::borrow::Cow<'a, str>> {
        let lexical = typed_lexical(self.primitive, scalar)?;
        let Some(stated) = self
            .stated
            .filter(|stated| stated.primitive != self.primitive || stated.holds.is_some())
        else {
            return Some(lexical);
        };
        // The value as the stated datatype reads it, written as that
        // datatype spells it: the authored text may be outside its lexical
        // space (`TRUE`, `1e5` under `xsd:decimal`) where the value is not.
        let value = parse_lexical(stated.primitive, &lexical)?;
        let canonical = typed_lexical(stated.primitive, &value)?.into_owned();
        if let Some((least, most)) = stated.holds {
            let crate::instances::ScalarValue::Integer(n) = value else {
                return None;
            };
            (least..=most).contains(&i128::from(n)).then_some(())?;
        }
        Some(std::borrow::Cow::Owned(canonical))
    }
}

/// Whether a value of `primitive` is a number, which a bound applies to.
pub fn is_numeric(primitive: &str) -> bool {
    matches!(primitive, "integer" | "float" | "double" | "decimal")
}

/// Whether a value of `primitive` is text, which a pattern applies to: a
/// number or a boolean is not.
pub fn is_text(primitive: &str) -> bool {
    !is_numeric(primitive) && primitive != "boolean"
}

/// Whether a scalar's kind satisfies a primitive range, with JSON Schema
/// number semantics: an integer is a valid float/double/decimal, and an
/// integral float (`5.0`) is a valid integer. Everything outside the numeric
/// and boolean families — strings, dates, URIs — is string-kinded. Shared by
/// the validator and the writers so "conforms" means one thing everywhere.
pub fn kind_matches(primitive: &str, scalar: &crate::instances::ScalarValue) -> bool {
    use crate::instances::ScalarValue;
    match primitive {
        "integer" => match scalar {
            ScalarValue::Integer(_) => true,
            ScalarValue::Float(f) => f.fract() == 0.0,
            _ => false,
        },
        "float" | "double" | "decimal" => {
            matches!(scalar, ScalarValue::Integer(_) | ScalarValue::Float(_))
        }
        "boolean" => matches!(scalar, ScalarValue::Boolean(_)),
        _ => matches!(scalar, ScalarValue::String(_)),
    }
}

/// `text` read as `primitive` reads it: an integer, a finite number, or a
/// boolean in any case, and `None` when the text is none of these; for a
/// primitive whose values are text, the text itself. Shared by whatever
/// reads an authored string as a typed value, so they read it one way.
pub fn parse_lexical(primitive: &str, text: &str) -> Option<crate::instances::ScalarValue> {
    use crate::instances::ScalarValue;
    match primitive {
        "integer" => text.parse().ok().map(ScalarValue::Integer),
        "float" | "double" | "decimal" => text
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(ScalarValue::Float),
        "boolean" => match text.to_ascii_lowercase().as_str() {
            "true" => Some(ScalarValue::Boolean(true)),
            "false" => Some(ScalarValue::Boolean(false)),
            _ => None,
        },
        _ => Some(ScalarValue::String(text.to_string())),
    }
}

/// An XSD datatype panschema can check a value against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct XsdDatatype {
    iri: &'static str,
    /// The LinkML primitive whose lexical space the datatype has.
    primitive: &'static str,
    /// The least and greatest integer the datatype holds, where it holds
    /// fewer than `xsd:integer` does.
    holds: Option<(i128, i128)>,
}

/// The XSD datatype with the local name `local`, case-sensitive as XSD's
/// names are.
fn xsd_datatype_named(local: &str) -> Option<XsdDatatype> {
    macro_rules! xsd {
        ($local:literal) => {
            concat!("http://www.w3.org/2001/XMLSchema#", $local)
        };
    }
    const UNBOUNDED: i128 = i128::MAX;
    let (iri, primitive, holds) = match local {
        "string" => (xsd!("string"), "string", None),
        "normalizedString" => (xsd!("normalizedString"), "string", None),
        "token" => (xsd!("token"), "string", None),
        "integer" => (xsd!("integer"), "integer", None),
        "long" => (
            xsd!("long"),
            "integer",
            Some((i128::from(i64::MIN), i128::from(i64::MAX))),
        ),
        "int" => (
            xsd!("int"),
            "integer",
            Some((i128::from(i32::MIN), i128::from(i32::MAX))),
        ),
        "short" => (
            xsd!("short"),
            "integer",
            Some((i128::from(i16::MIN), i128::from(i16::MAX))),
        ),
        "byte" => (
            xsd!("byte"),
            "integer",
            Some((i128::from(i8::MIN), i128::from(i8::MAX))),
        ),
        "nonNegativeInteger" => (xsd!("nonNegativeInteger"), "integer", Some((0, UNBOUNDED))),
        "positiveInteger" => (xsd!("positiveInteger"), "integer", Some((1, UNBOUNDED))),
        "nonPositiveInteger" => (xsd!("nonPositiveInteger"), "integer", Some((-UNBOUNDED, 0))),
        "negativeInteger" => (xsd!("negativeInteger"), "integer", Some((-UNBOUNDED, -1))),
        "unsignedLong" => (
            xsd!("unsignedLong"),
            "integer",
            Some((0, i128::from(u64::MAX))),
        ),
        "unsignedInt" => (
            xsd!("unsignedInt"),
            "integer",
            Some((0, i128::from(u32::MAX))),
        ),
        "unsignedShort" => (
            xsd!("unsignedShort"),
            "integer",
            Some((0, i128::from(u16::MAX))),
        ),
        "unsignedByte" => (
            xsd!("unsignedByte"),
            "integer",
            Some((0, i128::from(u8::MAX))),
        ),
        "float" => (xsd!("float"), "float", None),
        "double" => (xsd!("double"), "double", None),
        "decimal" => (xsd!("decimal"), "decimal", None),
        "boolean" => (xsd!("boolean"), "boolean", None),
        "date" => (xsd!("date"), "date", None),
        "dateTime" => (xsd!("dateTime"), "datetime", None),
        "time" => (xsd!("time"), "time", None),
        "anyURI" => (xsd!("anyURI"), "uri", None),
        "NCName" => (xsd!("NCName"), "ncname", None),
        _ => return None,
    };
    Some(XsdDatatype {
        iri,
        primitive,
        holds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A datatype reads back as a type of its XSD datatype's primitive, at
    /// its own IRI, or naming the XSD datatype where that is narrower than
    /// the primitive's own and keeping its IRI as the type's
    /// `definition_uri`, so the type writes back where it was read from;
    /// one outside XSD reads as no type.
    #[test]
    fn a_datatype_reads_as_the_type_it_was_written_from() {
        let own = "https://example.org/t/Zip";
        assert_eq!(
            type_of_datatype(own, &format!("{XSD_NS}string")),
            Some(TypeOfDatatype {
                primitive: "string",
                uri: own.to_string(),
                definition_uri: None
            })
        );
        let narrower =
            type_of_datatype(own, &format!("{XSD_NS}nonNegativeInteger")).expect("an XSD datatype");
        assert_eq!(
            narrower,
            TypeOfDatatype {
                primitive: "integer",
                uri: format!("{XSD_NS}nonNegativeInteger"),
                definition_uri: Some(own.to_string())
            }
        );
        let mut type_def = crate::linkml::TypeDefinition::new("Zip");
        type_def.uri = Some(narrower.uri);
        type_def.definition_uri = narrower.definition_uri;
        assert_eq!(
            crate::linkml_resolve::type_iri_string(
                "Zip",
                &type_def,
                &crate::linkml::SchemaDefinition::new("t")
            ),
            own,
            "the type is declared at the datatype it was read from"
        );
        assert_eq!(type_of_datatype(own, "https://example.org/t/Code"), None);
    }

    /// A bound binds a number, and OWL 2 lets a pattern restrict only its
    /// string datatypes and `xsd:anyURI`.
    #[test]
    fn a_bound_binds_numbers_and_a_pattern_binds_owl_s_text_datatypes() {
        let numeric: Vec<_> = ["integer", "float", "double", "decimal", "boolean", "string"]
            .into_iter()
            .filter(|primitive| is_numeric(primitive))
            .collect();
        assert_eq!(numeric, ["integer", "float", "double", "decimal"]);
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "id: https://example.org/t\nname: t\ntypes:\n  Token: {typeof: string, uri: xsd:token}\n",
        )
        .expect("parse schema");
        let takes: Vec<_> = [
            "string", "Token", "uri", "ncname", "integer", "date", "boolean",
        ]
        .into_iter()
        .filter(|range| {
            LiteralType::of(&schema, range).is_some_and(|literal| literal.takes_pattern())
        })
        .collect();
        assert_eq!(takes, ["string", "Token", "uri", "ncname"]);
    }

    /// XSD anchors a pattern at both ends and reads `^` and `$` as plain
    /// characters, where LinkML's validator searches for a match.
    #[test]
    fn a_pattern_reads_in_xsd_as_the_strings_it_finds_a_match_in() {
        for (linkml, xsd) in [
            ("^[0-9]{5}$", Some("[0-9]{5}")),
            ("^9", Some("9.*")),
            ("9", Some(".*9.*")),
            ("", Some(".*")),
            ("^a|b$", Some("a.*|.*b")),
            ("^(a|b)$", Some("(a|b)")),
            (r"^https?:\/\/", Some("https?://.*")),
            (r"^\$[0-9]+$", Some("$[0-9]+")),
            (r"^[^$\]]$", Some(r"[^$\]]")),
            (r"^[]a]$", Some(r"[\]a]")),
            (r"^\d+\.\d{2,}$", Some(r"\d+\.\d{2,}")),
            ("^a{,3}$", Some("a{0,3}")),
            ("^a{x}$", Some(r"a\{x\}")),
            ("(?i)a", None),
            (r"\bword", None),
            ("a*?", None),
            ("a{2}+", None),
            ("a$b", None),
            ("a^b", None),
            ("^^a", None),
            ("(^a)", None),
            (r"(a)\1", None),
            ("[a[b]", None),
            ("(a", None),
            ("a)", None),
        ] {
            assert_eq!(xsd_pattern(linkml).as_deref(), xsd, "{linkml}");
        }
    }

    /// An `xsd:pattern` read back matches what XSD matches it against,
    /// and one panschema wrote reads as the pattern it was written from.
    #[test]
    fn an_xsd_pattern_reads_as_the_linkml_pattern_it_was_written_from() {
        for (xsd, linkml) in [
            ("[0-9]{5}", Some("^[0-9]{5}$")),
            ("9.*", Some("^9")),
            (".*9.*", Some("9")),
            ("a|b", Some("^a$|^b$")),
            ("a.*|.*b", Some("^a|b$")),
            ("(a|b)c", Some("^(a|b)c$")),
            ("(a)|b", Some("^(a)$|^b$")),
            ("[(]a|b", Some("^[(]a$|^b$")),
            ("[)]", Some("^[)]$")),
            ("[a^$]", Some("^[a^$]$")),
            (r"a\.*", Some(r"^a\.*$")),
            (r"a\\.*", Some(r"^a\\")),
            ("$[0-9]+^", Some(r"^\$[0-9]+\^$")),
            ("[^$]", Some("^[^$]$")),
            (r"\$", Some(r"^\$$")),
            (r"\i\c*", None),
            (r"\p{L}", None),
            ("[a-z-[aeiou]]", None),
        ] {
            assert_eq!(linkml_pattern_of_xsd(xsd).as_deref(), linkml, "{xsd}");
        }
        for pattern in ["^[0-9]{5}$", "^9", "9", "^a|b$", r"^\d+\.\d$"] {
            assert_eq!(
                xsd_pattern(pattern).and_then(|xsd| linkml_pattern_of_xsd(&xsd)),
                Some(pattern.to_string()),
                "a pattern written to XSD reads back as written"
            );
        }
    }

    #[test]
    fn rdf_rdfs_owl_and_xsd_are_built_in_vocabularies() {
        let builtin: Vec<_> = [
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString",
            "http://www.w3.org/2000/01/rdf-schema#Literal",
            "http://www.w3.org/2002/07/owl#real",
            "http://www.w3.org/2001/XMLSchema#string",
            "https://example.org/t/Zip",
        ]
        .into_iter()
        .map(in_builtin_vocabulary)
        .collect();
        assert_eq!(builtin, [true, true, true, true, false]);
    }

    #[test]
    fn text_is_read_as_its_primitive_reads_it_or_not_at_all() {
        use crate::instances::ScalarValue::{Boolean, Float, Integer, String as Text};
        for (primitive, text, want) in [
            ("integer", "42", Some(Integer(42))),
            ("integer", "-5", Some(Integer(-5))),
            ("integer", "1.5", None),
            ("float", "1.5", Some(Float(1.5))),
            ("double", "42", Some(Float(42.0))),
            ("decimal", "inf", None),
            ("float", "b1", None),
            ("boolean", "true", Some(Boolean(true))),
            ("boolean", "FALSE", Some(Boolean(false))),
            ("boolean", "yes", None),
            ("string", "b1", Some(Text("b1".to_string()))),
            ("uriorcurie", "42", Some(Text("42".to_string()))),
        ] {
            assert_eq!(
                parse_lexical(primitive, text),
                want,
                "`{text}` as {primitive}"
            );
        }
    }

    #[test]
    fn canonicalizes_common_aliases() {
        assert_eq!(canonical_primitive("int"), Some("integer"));
        assert_eq!(canonical_primitive("bool"), Some("boolean"));
        assert_eq!(canonical_primitive("str"), Some("string"));
        assert_eq!(canonical_primitive("integer"), Some("integer"));
    }

    #[test]
    fn non_primitive_is_none() {
        assert_eq!(canonical_primitive("Warehouse"), None);
        assert_eq!(canonical_primitive("MyEnum"), None);
    }

    #[test]
    fn alias_maps_to_the_canonical_xsd_datatype_not_a_fabrication() {
        // `int` must resolve to xsd:integer, never a nonexistent xsd:int.
        assert_eq!(
            xsd_datatype_iri("int").as_deref(),
            Some("http://www.w3.org/2001/XMLSchema#integer")
        );
        assert_eq!(
            xsd_datatype_iri("datetime").as_deref(),
            Some("http://www.w3.org/2001/XMLSchema#dateTime")
        );
    }

    #[test]
    fn non_primitive_has_no_xsd_datatype() {
        assert_eq!(xsd_datatype_iri("Warehouse"), None);
    }

    #[test]
    fn a_type_reaches_the_primitive_its_nearest_base_names_whatever_its_uri() {
        use crate::linkml::{SchemaDefinition, TypeDefinition};
        let root_type = |uri: Option<&str>, base: Option<&str>| {
            let mut schema = SchemaDefinition::new("s");
            let mut type_def = TypeDefinition::new("T");
            type_def.uri = uri.map(str::to_string);
            type_def.base = base.map(str::to_string);
            schema.types.insert("T".to_string(), type_def);
            schema
        };
        // Each `base` LinkML's own `types.yaml` gives its built-in types,
        // then the other spellings its validator reads, in any case.
        for (base, primitive) in [
            ("str", "string"),
            ("int", "integer"),
            ("Bool", "boolean"),
            ("float", "double"),
            ("Decimal", "decimal"),
            ("XSDTime", "time"),
            ("XSDDate", "date"),
            ("XSDDateTime", "datetime"),
            ("URIorCURIE", "uriorcurie"),
            ("URI", "uri"),
            ("Curie", "curie"),
            ("NCName", "ncname"),
            ("ElementIdentifier", "objectidentifier"),
            ("NodeIdentifier", "nodeidentifier"),
            ("Identifier", "string"),
            ("integer", "integer"),
            ("bool", "boolean"),
            ("boolean", "boolean"),
            ("double", "double"),
            ("decimal", "decimal"),
            ("xsddate", "date"),
            ("xsddatetime", "datetime"),
            ("xsdtime", "time"),
            ("uri", "uri"),
        ] {
            assert_eq!(
                base_primitive(base),
                Some(primitive),
                "wrong primitive for `base: {base}`"
            );
            assert_eq!(
                effective_primitive(&root_type(Some("ex:T"), Some(base)), "T"),
                Some(primitive),
                "a root type with `base: {base}`"
            );
        }
        assert_eq!(base_primitive("Nonsense"), None);
        assert_eq!(
            effective_primitive(&root_type(Some("xsd:integer"), Some("str")), "T"),
            Some("string"),
            "the base decides, not an XSD uri naming another primitive"
        );
        for (uri, base) in [
            (Some("xsd:integer"), None),
            (Some("ex:T"), Some("Nonsense")),
        ] {
            assert_eq!(
                effective_primitive(&root_type(uri, base), "T"),
                Some("string"),
                "a root type with no base LinkML knows reads as a string, uri {uri:?}, base {base:?}"
            );
        }
        let derived: SchemaDefinition = serde_norway::from_str(
            "name: s\ntypes:\n  Respelled: {typeof: integer, base: str}\n  \
             Recounted: {typeof: string, base: int}\n  Under: {typeof: Respelled}\n  \
             Odd: {typeof: integer, base: Nonsense}\n  Plain: {typeof: integer}\n",
        )
        .expect("schema");
        for (range, primitive) in [
            ("Respelled", "string"),
            ("Recounted", "integer"),
            ("Under", "string"),
            ("Odd", "string"),
            ("Plain", "integer"),
        ] {
            assert_eq!(
                effective_primitive(&derived, range),
                Some(primitive),
                "`{range}` reads the nearest base stated up its chain, else its built-in's"
            );
        }
    }

    #[test]
    fn a_type_reads_its_literal_type_and_pattern_up_its_chain() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "
id: https://example.org/t
name: t
prefixes:
  t: https://example.org/t/
  x: http://www.w3.org/2001/XMLSchema#
types:
  Tally: {typeof: integer, uri: xsd:nonNegativeInteger, pattern: '^t'}
  Count: {typeof: Tally, uri: t:Count, pattern: '^c'}
  Short: {typeof: Count, uri: x:short}
  Year: {typeof: integer, uri: xsd:gYear}
  Miscased: {typeof: string, uri: xsd:datetime}
  Lookalike: {typeof: string, uri: t:integer}
  Bare: {typeof: integer}
  Rooted: {uri: t:Rooted}
  Ratio: {uri: t:Ratio, base: float}
  Single: {uri: xsd:float, base: float}
  Respelled: {typeof: integer, base: str}
  Loopy: {typeof: Loopy}
",
        )
        .expect("schema");
        for (range, literal) in [
            ("string", Some(("string", "string"))),
            ("Tally", Some(("integer", "nonNegativeInteger"))),
            ("Count", Some(("integer", "nonNegativeInteger"))),
            ("Short", Some(("integer", "short"))),
            ("Year", Some(("integer", "integer"))),
            ("Miscased", Some(("string", "string"))),
            ("Lookalike", Some(("string", "string"))),
            ("Bare", Some(("integer", "integer"))),
            ("Rooted", Some(("string", "string"))),
            ("Ratio", Some(("double", "double"))),
            ("Single", Some(("double", "float"))),
            ("Respelled", Some(("string", "string"))),
            ("Loopy", None),
            ("Missing", None),
        ] {
            assert_eq!(
                LiteralType::of(&schema, range).map(|l| (l.primitive, l.datatype.to_string())),
                literal.map(|(primitive, local)| (primitive, format!("{XSD_NS}{local}"))),
                "`{range}` takes the nearest `uri` naming an XSD datatype a value can be \
                 checked against, else its primitive's, and nothing where it reaches no primitive"
            );
        }
        assert_eq!(
            type_chain(&schema, "Loopy").len(),
            1,
            "a cycle stops the walk"
        );
        assert_eq!(
            type_chain(&schema, "Short").len(),
            3,
            "the walk stops at a built-in"
        );
    }

    #[test]
    fn a_literal_of_a_stated_datatype_is_one_the_datatype_holds() {
        use crate::linkml::{SchemaDefinition, TypeDefinition};
        let lexical = |typeof_: &str, uri: &str, scalar: ScalarValue| {
            let mut schema = SchemaDefinition::new("s");
            let mut type_def = TypeDefinition::new("T");
            type_def.typeof_ = Some(typeof_.to_string());
            type_def.uri = Some(uri.to_string());
            schema.types.insert("T".to_string(), type_def);
            LiteralType::of(&schema, "T")
                .expect("a literal type")
                .lexical(&scalar)
                .map(std::borrow::Cow::into_owned)
        };
        let text = |s: &str| ScalarValue::String(s.to_string());
        for (typeof_, uri, scalar, expected) in [
            (
                "integer",
                "xsd:nonNegativeInteger",
                ScalarValue::Integer(0),
                Some("0"),
            ),
            (
                "integer",
                "xsd:nonNegativeInteger",
                ScalarValue::Integer(-1),
                None,
            ),
            (
                "integer",
                "xsd:positiveInteger",
                ScalarValue::Integer(1),
                Some("1"),
            ),
            (
                "integer",
                "xsd:positiveInteger",
                ScalarValue::Integer(0),
                None,
            ),
            (
                "integer",
                "xsd:nonPositiveInteger",
                ScalarValue::Integer(0),
                Some("0"),
            ),
            (
                "integer",
                "xsd:nonPositiveInteger",
                ScalarValue::Integer(1),
                None,
            ),
            (
                "integer",
                "xsd:negativeInteger",
                ScalarValue::Integer(-1),
                Some("-1"),
            ),
            (
                "integer",
                "xsd:negativeInteger",
                ScalarValue::Integer(0),
                None,
            ),
            (
                "integer",
                "xsd:byte",
                ScalarValue::Integer(-128),
                Some("-128"),
            ),
            ("integer", "xsd:byte", ScalarValue::Integer(128), None),
            (
                "integer",
                "xsd:short",
                ScalarValue::Integer(32_767),
                Some("32767"),
            ),
            ("integer", "xsd:short", ScalarValue::Integer(-32_769), None),
            (
                "integer",
                "xsd:int",
                ScalarValue::Integer(-2_147_483_648),
                Some("-2147483648"),
            ),
            (
                "integer",
                "xsd:int",
                ScalarValue::Integer(2_147_483_648),
                None,
            ),
            (
                "integer",
                "xsd:long",
                ScalarValue::Integer(i64::MIN),
                Some("-9223372036854775808"),
            ),
            (
                "integer",
                "xsd:unsignedByte",
                ScalarValue::Integer(255),
                Some("255"),
            ),
            (
                "integer",
                "xsd:unsignedByte",
                ScalarValue::Integer(256),
                None,
            ),
            (
                "integer",
                "xsd:unsignedShort",
                ScalarValue::Integer(65_535),
                Some("65535"),
            ),
            (
                "integer",
                "xsd:unsignedShort",
                ScalarValue::Integer(-1),
                None,
            ),
            (
                "integer",
                "xsd:unsignedInt",
                ScalarValue::Integer(4_294_967_295),
                Some("4294967295"),
            ),
            (
                "integer",
                "xsd:unsignedInt",
                ScalarValue::Integer(4_294_967_296),
                None,
            ),
            (
                "integer",
                "xsd:unsignedLong",
                ScalarValue::Integer(i64::MAX),
                Some("9223372036854775807"),
            ),
            (
                "integer",
                "xsd:unsignedLong",
                ScalarValue::Integer(-1),
                None,
            ),
            (
                "integer",
                "xsd:integer",
                ScalarValue::Integer(-1),
                Some("-1"),
            ),
            ("integer", "xsd:string", ScalarValue::Integer(5), Some("5")),
            (
                "string",
                "xsd:dateTime",
                text("2024-01-01T00:00:00"),
                Some("2024-01-01T00:00:00"),
            ),
            ("string", "xsd:dateTime", text("tomorrow"), None),
            ("string", "xsd:integer", text("12"), Some("12")),
            ("string", "xsd:integer", text("+12"), Some("12")),
            ("string", "xsd:boolean", text("TRUE"), Some("true")),
            ("string", "xsd:decimal", text("1e5"), Some("100000")),
            ("string", "xsd:integer", text("abc"), None),
            ("string", "xsd:nonNegativeInteger", text("-3"), None),
            ("float", "xsd:decimal", ScalarValue::Float(2.5), Some("2.5")),
            ("float", "xsd:decimal", ScalarValue::Float(f64::NAN), None),
            ("double", "xsd:float", ScalarValue::Float(1.5), Some("1.5")),
            ("double", "xsd:float", ScalarValue::Float(1e300), None),
            ("integer", "xsd:nonNegativeInteger", text("5"), None),
        ] {
            assert_eq!(
                lexical(typeof_, uri, scalar.clone()).as_deref(),
                expected,
                "{scalar:?} under a `{typeof_}` type whose `uri` is `{uri}`"
            );
        }
    }

    #[test]
    fn every_builtin_primitive_canonicalizes_to_itself() {
        // Each canonical primitive name resolves to itself (pins every arm so
        // dropping one is caught, not silently None).
        for p in [
            "string",
            "integer",
            "boolean",
            "float",
            "double",
            "decimal",
            "time",
            "date",
            "datetime",
            "date_or_datetime",
            "uriorcurie",
            "curie",
            "uri",
            "ncname",
            "objectidentifier",
            "nodeidentifier",
            "jsonpointer",
            "jsonpath",
            "sparqlpath",
        ] {
            assert_eq!(canonical_primitive(p), Some(p), "`{p}` must be a primitive");
        }
    }

    #[test]
    fn xsd_datatype_iri_is_canonical_for_each_primitive() {
        // Pin the exact XSD local name each primitive maps to, so dropping an
        // arm (which would fall back to `xsd:string`) is caught.
        let xsd = "http://www.w3.org/2001/XMLSchema#";
        for (name, local) in [
            ("string", "string"),
            ("integer", "integer"),
            ("float", "float"),
            ("double", "double"),
            ("decimal", "decimal"),
            ("boolean", "boolean"),
            ("date", "date"),
            ("datetime", "dateTime"),
            ("time", "time"),
            ("uri", "anyURI"),
            ("uriorcurie", "anyURI"),
            ("ncname", "NCName"),
            // identifier types with no dedicated XSD datatype → xsd:string
            ("curie", "string"),
            ("jsonpointer", "string"),
        ] {
            assert_eq!(
                xsd_datatype_iri(name),
                Some(format!("{xsd}{local}")),
                "wrong XSD datatype for `{name}`"
            );
        }
    }

    use crate::instances::ScalarValue;
    use std::borrow::Cow;

    /// A built-in range's typed literal: its lexical form and datatype.
    fn typed(range: &str, scalar: &ScalarValue) -> Option<(String, &'static str)> {
        let schema = crate::linkml::SchemaDefinition::new("s");
        let primitive = effective_primitive(&schema, range)?;
        let lexical = typed_lexical(primitive, scalar)?;
        Some((lexical.into_owned(), xsd_datatype(primitive)?))
    }

    #[test]
    fn kind_phrases_carry_the_right_article_for_every_scalar_kind() {
        assert_eq!(
            scalar_kind_phrase(&ScalarValue::String("x".into())),
            "a string"
        );
        assert_eq!(scalar_kind_phrase(&ScalarValue::Integer(1)), "an integer");
        assert_eq!(scalar_kind_phrase(&ScalarValue::Float(1.5)), "a float");
        assert_eq!(scalar_kind_phrase(&ScalarValue::Boolean(true)), "a boolean");
        assert_eq!(with_article("integer"), "an integer");
        assert_eq!(with_article("float"), "a float");
        // The article follows the sound: "a URI", "an NCName".
        assert_eq!(with_article("uri"), "a uri");
        assert_eq!(with_article("uriorcurie"), "a uriorcurie");
        assert_eq!(with_article("ncname"), "an ncname");
    }

    #[test]
    fn a_kind_mismatch_yields_no_typed_literal() {
        // Some ⟺ conforming: callers need no separate kind check, and the
        // integral-float spelling can never round a non-integral value.
        assert_eq!(typed("integer", &ScalarValue::Float(5.7)), None);
        assert_eq!(typed("integer", &ScalarValue::String("abc".into())), None);
        assert_eq!(typed("string", &ScalarValue::Integer(42)), None);
        assert_eq!(typed("boolean", &ScalarValue::String("true".into())), None);
        assert_eq!(typed("integer", &ScalarValue::Float(f64::NAN)), None);
    }

    #[test]
    fn a_non_primitive_range_yields_no_typed_literal() {
        assert_eq!(typed("Warehouse", &ScalarValue::String("x".into())), None);
        assert_eq!(typed("MyEnum", &ScalarValue::String("x".into())), None);
    }

    #[test]
    fn conforming_values_take_the_ranges_datatype_and_canonical_spelling() {
        assert_eq!(
            typed("integer", &ScalarValue::Float(5.0)),
            Some(("5".to_string(), "http://www.w3.org/2001/XMLSchema#integer")),
            "an integral float spells as an integer"
        );
        assert_eq!(
            typed("float", &ScalarValue::Integer(4)),
            Some(("4".to_string(), "http://www.w3.org/2001/XMLSchema#float")),
        );
        assert_eq!(
            typed("decimal", &ScalarValue::Integer(4)),
            Some(("4".to_string(), "http://www.w3.org/2001/XMLSchema#decimal")),
        );
        assert_eq!(
            typed("boolean", &ScalarValue::Boolean(true)),
            Some((
                "true".to_string(),
                "http://www.w3.org/2001/XMLSchema#boolean"
            )),
        );
    }

    #[test]
    fn the_string_passthrough_borrows_rather_than_cloning() {
        let value = ScalarValue::String("hello".into());
        let lexical = typed_lexical("string", &value).expect("conforms");
        assert!(
            matches!(lexical, Cow::Borrowed("hello")),
            "the dominant string case must not allocate"
        );
    }

    #[test]
    fn non_finite_floats_take_xsd_spellings_under_float_and_double() {
        // Rust's Display says `inf`, which is outside XSD's lexical space;
        // the XSD spellings are INF / -INF / NaN.
        for range in ["float", "double"] {
            assert_eq!(
                typed(range, &ScalarValue::Float(f64::INFINITY)).map(|(l, _)| l),
                Some("INF".to_string())
            );
            assert_eq!(
                typed(range, &ScalarValue::Float(f64::NEG_INFINITY)).map(|(l, _)| l),
                Some("-INF".to_string())
            );
            assert_eq!(
                typed(range, &ScalarValue::Float(f64::NAN)).map(|(l, _)| l),
                Some("NaN".to_string())
            );
        }
    }

    #[test]
    fn decimal_has_no_form_for_non_finite_values() {
        assert_eq!(typed("decimal", &ScalarValue::Float(f64::NAN)), None);
        assert_eq!(typed("decimal", &ScalarValue::Float(f64::INFINITY)), None);
    }

    #[test]
    fn finite_floats_keep_their_plain_spelling_under_every_float_family_range() {
        for range in ["float", "double", "decimal"] {
            assert_eq!(
                typed(range, &ScalarValue::Float(2.5)).map(|(l, _)| l),
                Some("2.5".to_string()),
                "a finite float under `{range}` spells as itself"
            );
        }
    }

    #[test]
    fn a_float_range_rejects_values_outside_single_precision() {
        assert_eq!(
            typed("float", &ScalarValue::Float(1e300)),
            None,
            "a conforming processor would read the literal back as INF"
        );
        assert!(
            typed("float", &ScalarValue::Float(3.0e38)).is_some(),
            "values inside f32's range keep the typed form"
        );
        assert!(
            typed("float", &ScalarValue::Float(f64::from(f32::MAX))).is_some(),
            "the boundary itself is representable, so it keeps the typed form"
        );
        assert!(
            typed("double", &ScalarValue::Float(1e300)).is_some(),
            "double's value space holds it"
        );
    }

    #[test]
    fn a_class_or_enum_outranks_a_type_of_its_name_and_a_built_in_outranks_both() {
        let schema: crate::linkml::SchemaDefinition = serde_norway::from_str(
            "\
name: s
types: {Score: {typeof: integer}, Depot: {typeof: integer}, Stage: {typeof: integer}}
classes: {Depot: {}, date: {}}
enums: {Stage: {}, time: {}}
",
        )
        .unwrap();
        for (range, primitive) in [
            ("Score", Some("integer")),
            ("int", Some("integer")),
            ("Depot", None),
            ("Stage", None),
            ("Nowhere", None),
            ("date", Some("date")),
            ("time", Some("time")),
        ] {
            assert_eq!(range_primitive(&schema, range), primitive, "`{range}`");
        }
    }

    #[test]
    fn date_lexicals_are_gated_at_the_grammar() {
        let ok = ScalarValue::String("2024-06-01".into());
        assert!(typed("date", &ok).is_some());
        for good in [
            "2024-06-01Z",
            "2024-06-01+05:30",
            "-0044-03-15",
            "12024-06-01",
        ] {
            assert!(
                typed("date", &ScalarValue::String(good.into())).is_some(),
                "`{good}` is a valid xsd:date lexical"
            );
        }
        for bad in [
            "tomorrow",
            "2024-6-1",
            "2024-13-01",
            "2024-06-32",
            "2024-06",
            "202-06-01",
            // A multi-byte character near the end must not panic the
            // timezone probe's byte-offset split.
            "2024-06-0é",
        ] {
            assert_eq!(
                typed("date", &ScalarValue::String(bad.into())),
                None,
                "`{bad}` is outside xsd:date's lexical space"
            );
        }
    }

    #[test]
    fn time_and_datetime_lexicals_are_gated_at_the_grammar() {
        for good in ["09:30:00", "09:30:00.5Z", "24:00:00", "23:59:59-08:00"] {
            assert!(
                typed("time", &ScalarValue::String(good.into())).is_some(),
                "`{good}` is a valid xsd:time lexical"
            );
        }
        for bad in ["9:30", "25:00:00", "09:61:00", "09:30:00.", "noonish"] {
            assert_eq!(
                typed("time", &ScalarValue::String(bad.into())),
                None,
                "`{bad}` is outside xsd:time's lexical space"
            );
        }
        for good in ["2024-06-01T09:30:00", "2024-06-01T09:30:00.25+01:00"] {
            assert!(
                typed("datetime", &ScalarValue::String(good.into())).is_some(),
                "`{good}` is a valid xsd:dateTime lexical"
            );
        }
        for bad in [
            "2024-06-01 09:30:00",
            "2024-06-01T",
            "2024-06-01",
            "09:30:00",
        ] {
            assert_eq!(
                typed("datetime", &ScalarValue::String(bad.into())),
                None,
                "`{bad}` is outside xsd:dateTime's lexical space"
            );
        }
    }
}
