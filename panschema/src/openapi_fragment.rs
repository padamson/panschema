//! The part of a service's OpenAPI document that its schema cannot say:
//! sign-in, uploads, domain actions, `info`, and security schemes, written
//! by hand as an OpenAPI fragment and merged into the generated document.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::io::{IoError, IoResult};
use crate::openapi_operations::without_names;
use crate::openapi_writer::is_component_name;

/// Why a fragment and the generated document make no one document.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum FragmentError {
    #[error("{0} is not a mapping")]
    NotAMapping(String),
    #[error("{0} is not a list")]
    NotAList(String),
    #[error("the fragment is written for OpenAPI {0}, and the document is OpenAPI 3.1")]
    Version(String),
    #[error("the fragment's {at} has `{name}`, which OpenAPI 3.1 does not have there")]
    UnknownField { at: String, name: String },
    #[error(
        "the fragment has `jsonSchemaDialect`, which would change how the generated components \
         read; they are in OpenAPI 3.1's own dialect"
    )]
    Dialect,
    #[error("the fragment's `{0}` is not text; put it in quotes")]
    NotText(String),
    #[error("the fragment's path `{0}` does not begin with `/`")]
    PathWithNoSlash(String),
    #[error("the fragment's path `{path}` is already in the document, as `{taken}`")]
    PathTaken { path: String, taken: String },
    #[error("the fragment's operation id `{0}` is already in the document")]
    OperationIdTaken(String),
    #[error("the fragment's `components.{kind}.{name}` is already in the document")]
    ComponentTaken { kind: String, name: String },
    #[error(
        "the fragment's `components.{kind}.{name}` has a name no component can have; one takes \
         only the letters A to Z, digits, `.`, `-`, and `_`"
    )]
    ComponentName { kind: String, name: String },
    #[error("the fragment refers to `{0}`, which the document does not have")]
    Dangling(String),
    #[error(
        "the fragment refers to `{0}`, which is another file; the document is one file, so put \
         what it names in the fragment"
    )]
    AnotherFile(String),
    #[error(
        "the fragment requires the security scheme `{0}`, which `components.securitySchemes` \
         does not have"
    )]
    NoSecurityScheme(String),
    #[error("the fragment links to the operation `{0}`, which the document does not have")]
    NoOperation(String),
}

/// The fragment at `path`, which is YAML or JSON.
pub fn read_fragment(path: &Path) -> IoResult<Value> {
    let named = |e: &dyn std::fmt::Display| {
        IoError::Parse(format!("OpenAPI fragment `{}`: {e}", path.display()))
    };
    let text = std::fs::read_to_string(path).map_err(|e| named(&e))?;
    // By way of YAML's own value, which refuses a key given twice, merges a
    // `<<`, and takes a status code written as a number.
    let mut yaml: serde_norway::Value = serde_norway::from_str(&text).map_err(|e| named(&e))?;
    yaml.apply_merge().map_err(|e| named(&e))?;
    if let Some(key) = key_twice(&yaml) {
        return Err(named(&format!("`{key}` is given as a number and as text")));
    }
    serde_json::to_value(yaml).map_err(|e| named(&e))
}

/// A number that one mapping in `yaml` has as a key and as a text key too:
/// two keys to YAML, and one to JSON.
fn key_twice(yaml: &serde_norway::Value) -> Option<String> {
    use serde_norway::Value as Yaml;
    match yaml {
        Yaml::Mapping(map) => map
            .keys()
            .filter_map(|key| match key {
                Yaml::Number(number) => Some(number.to_string()),
                _ => None,
            })
            .find(|key| map.contains_key(key.as_str()))
            .or_else(|| map.values().find_map(key_twice)),
        Yaml::Sequence(items) => items.iter().find_map(key_twice),
        _ => None,
    }
}

const INFO: [&str; 7] = [
    "title",
    "summary",
    "description",
    "termsOfService",
    "version",
    "contact",
    "license",
];

const COMPONENT_KINDS: [&str; 10] = [
    "schemas",
    "responses",
    "parameters",
    "examples",
    "requestBodies",
    "headers",
    "securitySchemes",
    "links",
    "callbacks",
    "pathItems",
];

const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

/// What a path item has beside its methods.
const PATH_ITEM: [&str; 5] = ["$ref", "summary", "description", "servers", "parameters"];

const OPERATION: [&str; 12] = [
    "tags",
    "summary",
    "description",
    "externalDocs",
    "operationId",
    "parameters",
    "requestBody",
    "responses",
    "callbacks",
    "deprecated",
    "security",
    "servers",
];

/// Add to `document` everything `fragment` has. Its `info` goes over the
/// document's; anything else the document already has is refused.
pub(crate) fn merge(document: &mut Value, fragment: Value) -> Result<(), FragmentError> {
    let mut referred = Referred::default();
    referred.read(&fragment, false);

    for (name, value) in mapping(fragment, "the fragment".to_string())? {
        match name.as_str() {
            "openapi" => check_version(&value)?,
            "jsonSchemaDialect" => return Err(FragmentError::Dialect),
            "info" => merge_info(member(document, "info"), value)?,
            "paths" => merge_paths(member(document, "paths"), value)?,
            "components" => merge_components(member(document, "components"), value)?,
            "webhooks" | "externalDocs" => {
                document[&name] = Value::Object(mapping(value, named(&name))?);
            }
            "servers" | "security" | "tags" if !value.is_array() => {
                return Err(FragmentError::NotAList(named(&name)));
            }
            "servers" | "security" | "tags" => document[&name] = value,
            _ if is_extension(&name) => document[&name] = value,
            _ => return Err(unknown("top level", &name)),
        }
    }

    let operations = operations(document)?;
    let mut ids = BTreeSet::new();
    let mut named_ids = operations
        .iter()
        .filter_map(|(_, o)| o.get("operationId")?.as_str());
    if let Some(twice) = named_ids.find(|id| !ids.insert(*id)) {
        return Err(FragmentError::OperationIdTaken(twice.to_string()));
    }
    check_security(document, &operations)?;
    referred.check(document, &ids)
}

fn check_version(version: &Value) -> Result<(), FragmentError> {
    match version.as_str() {
        None => Err(FragmentError::NotText("openapi".to_string())),
        Some(v) if v == "3.1" || v.starts_with("3.1.") => Ok(()),
        Some(other) => Err(FragmentError::Version(other.to_string())),
    }
}

fn merge_info(info: &mut Map<String, Value>, fragment: Value) -> Result<(), FragmentError> {
    let fragment = mapping(fragment, named("info"))?;
    check_fields(&fragment, "info", &[&INFO])?;
    for (name, value) in fragment {
        let at = format!("info.{name}");
        match name.as_str() {
            "contact" | "license" if !value.is_object() => {
                return Err(FragmentError::NotAMapping(named(&at)));
            }
            "contact" | "license" => {}
            // YAML reads an unquoted `2.0` as a number.
            _ if !is_extension(&name) && !value.is_string() => {
                return Err(FragmentError::NotText(at));
            }
            _ => {}
        }
        info.insert(name, value);
    }
    Ok(())
}

fn merge_paths(paths: &mut Map<String, Value>, fragment: Value) -> Result<(), FragmentError> {
    let mut held: BTreeMap<String, String> = paths
        .keys()
        .map(|path| (without_names(path), path.clone()))
        .collect();
    for (path, item) in mapping(fragment, named("paths"))? {
        if !is_extension(&path) {
            if !path.starts_with('/') {
                return Err(FragmentError::PathWithNoSlash(path));
            }
            if let Some(taken) = held.insert(without_names(&path), path.clone()) {
                return Err(FragmentError::PathTaken { path, taken });
            }
        }
        paths.insert(path, item);
    }
    Ok(())
}

fn merge_components(
    components: &mut Map<String, Value>,
    fragment: Value,
) -> Result<(), FragmentError> {
    let fragment = mapping(fragment, named("components"))?;
    check_fields(&fragment, "components", &[&COMPONENT_KINDS])?;
    for (kind, added) in fragment {
        if is_extension(&kind) {
            components.insert(kind, added);
            continue;
        }
        let added = mapping(added, named(&format!("components.{kind}")))?;
        let held = components.entry(kind.clone()).or_insert_with(|| json!({}));
        let held = held.as_object_mut().expect("the document's own mapping");
        for (name, component) in added {
            if !is_component_name(&name) {
                return Err(FragmentError::ComponentName { kind, name });
            }
            if held.contains_key(&name) {
                return Err(FragmentError::ComponentTaken { kind, name });
            }
            // JSON Schema has a `true` and a `false` schema.
            if !(component.is_object() || (kind == "schemas" && component.is_boolean())) {
                let at = format!("components.{kind}.{name}");
                return Err(FragmentError::NotAMapping(named(&at)));
            }
            held.insert(name, component);
        }
    }
    Ok(())
}

/// How a message names the fragment's `at`.
fn named(at: &str) -> String {
    format!("the fragment's `{at}`")
}

fn mapping(value: Value, what: String) -> Result<Map<String, Value>, FragmentError> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(FragmentError::NotAMapping(what)),
    }
}

/// The document's own mapping `name`, which is empty where it had none.
fn member<'d>(document: &'d mut Value, name: &str) -> &'d mut Map<String, Value> {
    let member = &mut document[name];
    if member.is_null() {
        *member = json!({});
    }
    member.as_object_mut().expect("the document's own mapping")
}

fn is_extension(name: &str) -> bool {
    name.starts_with("x-")
}

fn check_fields(
    map: &Map<String, Value>,
    at: &str,
    fields: &[&[&str]],
) -> Result<(), FragmentError> {
    let has = |name: &str| is_extension(name) || fields.iter().any(|f| f.contains(&name));
    match map.keys().find(|name| !has(name)) {
        Some(name) => Err(unknown(&format!("`{at}`"), name)),
        None => Ok(()),
    }
}

fn unknown(at: &str, name: &str) -> FragmentError {
    FragmentError::UnknownField {
        at: at.to_string(),
        name: name.to_string(),
    }
}

type Operations<'d> = Vec<(String, &'d Map<String, Value>)>;

/// Each operation of `document`, with its path and method: those of its
/// paths, webhooks, shared path items, and callbacks.
fn operations(document: &Value) -> Result<Operations<'_>, FragmentError> {
    let components = &document["components"];
    let mut items: Vec<(&String, &Value)> = [
        &document["paths"],
        &document["webhooks"],
        &components["pathItems"],
    ]
    .into_iter()
    .filter_map(Value::as_object)
    .flatten()
    .collect();
    items.extend(called_back(&components["callbacks"]));

    let mut operations = Vec::new();
    while let Some((path, item)) = items.pop() {
        if is_extension(path) {
            continue;
        }
        let Some(item) = item.as_object() else {
            return Err(FragmentError::NotAMapping(named(path)));
        };
        check_fields(item, path, &[&PATH_ITEM, &METHODS])?;
        for (method, operation) in METHODS.iter().filter_map(|m| Some((m, item.get(*m)?))) {
            let at = format!("{path} {method}");
            let Some(operation) = operation.as_object() else {
                return Err(FragmentError::NotAMapping(named(&at)));
            };
            check_fields(operation, &at, &[&OPERATION])?;
            items.extend(operation.get("callbacks").into_iter().flat_map(called_back));
            operations.push((at, operation));
        }
    }
    Ok(operations)
}

/// The path items of `callbacks`, each by the expression for its URL. A
/// callback may be a reference to another, which has none of its own.
fn called_back(callbacks: &Value) -> impl Iterator<Item = (&String, &Value)> {
    callbacks
        .as_object()
        .into_iter()
        .flat_map(Map::values)
        .filter_map(Value::as_object)
        .flatten()
        .filter(|(expression, _)| *expression != "$ref")
}

/// Refuse a requirement, of the document or of one of its operations, for a
/// scheme the document does not have.
fn check_security(
    document: &Value,
    operations: &[(String, &Map<String, Value>)],
) -> Result<(), FragmentError> {
    let schemes = &document["components"]["securitySchemes"];
    let of_operations = operations
        .iter()
        .filter_map(|(at, o)| Some((format!("{at} security"), o.get("security")?)));
    let of_document = document
        .get("security")
        .map(|s| ("security".to_string(), s));
    for (at, requirements) in of_operations.chain(of_document) {
        let Some(requirements) = requirements.as_array() else {
            return Err(FragmentError::NotAList(named(&at)));
        };
        for requirement in requirements {
            let Some(requirement) = requirement.as_object() else {
                return Err(FragmentError::NotAMapping(named(&at)));
            };
            if let Some(missing) = requirement.keys().find(|s| schemes.get(s).is_none()) {
                return Err(FragmentError::NoSecurityScheme(missing.clone()));
            }
        }
    }
    Ok(())
}

/// The fields whose mapping is keyed by names the author chose, so a key in
/// it that reads like a keyword is none.
const KEYED_BY_NAME: [&str; 17] = [
    "$defs",
    "callbacks",
    "content",
    "dependentSchemas",
    "encoding",
    "examples",
    "headers",
    "links",
    "parameters",
    "pathItems",
    "paths",
    "patternProperties",
    "properties",
    "requestBodies",
    "responses",
    "schemas",
    "webhooks",
];

/// What a fragment refers to, and the anchors it gives its own schemas.
#[derive(Default)]
struct Referred {
    targets: BTreeSet<String>,
    anchors: BTreeSet<String>,
    /// The operations its links name by id.
    operations: BTreeSet<String>,
}

impl Referred {
    /// Read `value`, whose keys are names rather than fields where
    /// `by_name`.
    fn read(&mut self, value: &Value, by_name: bool) {
        let map = match value {
            Value::Object(map) => map,
            Value::Array(items) => {
                items.iter().for_each(|item| self.read(item, false));
                return;
            }
            _ => return,
        };
        if by_name {
            map.values().for_each(|value| self.read(value, false));
            return;
        }
        // A schema with an `$id` is a document to itself.
        if map.get("$id").is_some_and(Value::is_string) {
            return;
        }
        for (key, value) in map {
            match (key.as_str(), value) {
                ("$ref" | "$dynamicRef" | "operationRef", Value::String(target)) => {
                    self.targets.insert(target.clone());
                }
                ("$anchor" | "$dynamicAnchor", Value::String(anchor)) => {
                    self.anchors.insert(anchor.clone());
                }
                ("discriminator", Value::Object(discriminator)) => {
                    let mapped = discriminator.get("mapping").and_then(Value::as_object);
                    let targets = mapped.into_iter().flat_map(Map::values);
                    // A plain name there is a schema's.
                    self.targets
                        .extend(targets.filter_map(Value::as_str).map(|target| {
                            if is_component_name(target) {
                                format!("#/components/schemas/{target}")
                            } else {
                                target.to_string()
                            }
                        }));
                }
                // Data, which may hold anything.
                ("example" | "default" | "const" | "enum" | "value", _)
                | ("examples", Value::Array(_)) => {}
                ("links", Value::Object(links)) => {
                    let ids = links
                        .values()
                        .filter_map(|link| link["operationId"].as_str());
                    self.operations.extend(ids.map(str::to_string));
                    self.read(value, true);
                }
                _ => self.read(value, KEYED_BY_NAME.contains(&key.as_str())),
            }
        }
    }

    /// Refuse what names nothing in `document`, whose operations have `ids`.
    fn check(self, document: &Value, ids: &BTreeSet<&str>) -> Result<(), FragmentError> {
        for target in self.targets {
            let Some(within) = target.strip_prefix('#') else {
                let before_path = target.split(['/', '?', '#']).next().unwrap_or_default();
                if before_path.contains(':') {
                    continue;
                }
                return Err(FragmentError::AnotherFile(target));
            };
            let names_something = percent_decoded(within).is_some_and(|within| {
                self.anchors.contains(&within) || document.pointer(&within).is_some()
            });
            if !names_something {
                return Err(FragmentError::Dangling(target));
            }
        }
        match self
            .operations
            .into_iter()
            .find(|id| !ids.contains(id.as_str()))
        {
            Some(id) => Err(FragmentError::NoOperation(id)),
            None => Ok(()),
        }
    }
}

/// `text` with each `%XX` the byte it stands for, or `None` where an escape
/// is malformed or the bytes are no text.
fn percent_decoded(text: &str) -> Option<String> {
    let mut parts = text.split('%');
    let mut bytes = parts.next()?.as_bytes().to_vec();
    for part in parts {
        bytes.push(u8::from_str_radix(part.get(..2)?, 16).ok()?);
        bytes.extend_from_slice(&part.as_bytes()[2..]);
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{OperationsConfig, RootOperations};
    use crate::openapi_operations::tests::{DEPOT, conforms_to_openapi_3_1, schema};
    use crate::openapi_writer::OpenApiWriter;

    fn read(text: &str) -> IoResult<Value> {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("extra.yaml");
        std::fs::write(&path, text).expect("write the fragment");
        read_fragment(&path)
    }

    /// A writer of the depot's document, its paths under `/v2`.
    fn writer() -> OpenApiWriter {
        let mut operations = OperationsConfig::default();
        let root = RootOperations {
            prefix: "/v2".to_string(),
            ..Default::default()
        };
        operations.roots.insert("Depot".to_string(), root);
        OpenApiWriter::new().with_operations(operations)
    }

    /// The depot's document with this fragment merged in.
    fn merged(text: &str) -> Result<Value, FragmentError> {
        let mut document = writer().document(&schema(DEPOT)).expect("a document");
        merge(&mut document, read(text).expect("YAML"))?;
        Ok(document)
    }

    #[test]
    fn what_the_fragment_has_is_in_the_document_beside_what_is_generated() {
        let fragment = include_str!("../tests/fixtures/depot_fragment.yaml");
        let generated = writer().document(&schema(DEPOT)).expect("a document");
        let document = writer()
            .with_fragment(read(fragment).expect("YAML"))
            .document(&schema(DEPOT))
            .expect("a document");
        let components = &document["components"];

        for (path, generated) in generated["paths"].as_object().expect("paths") {
            assert_eq!(&document["paths"][path], generated, "`{path}`");
        }
        for (name, generated) in generated["components"]["schemas"]
            .as_object()
            .expect("schemas")
        {
            assert_eq!(&components["schemas"][name], generated, "`{name}`");
        }
        assert_eq!(
            document["paths"]["/v2/sign-in"]["post"]["operationId"],
            "signIn"
        );
        assert_eq!(
            components["schemas"]["Credentials"]["required"],
            json!(["email", "password"])
        );
        assert_eq!(
            components["securitySchemes"],
            json!({ "session": { "type": "http", "scheme": "bearer" } })
        );
        assert_eq!(document["security"], json!([{ "session": [] }]));
        assert_eq!(
            document["servers"],
            json!([{ "url": "https://depot.example.org" }])
        );
        assert_eq!(
            document["info"],
            json!({
                "title": "Depot API",
                "description": "Ships parcels.",
                "license": { "name": "MIT" },
                "version": generated["info"]["version"]
            }),
            "the fragment's `info` goes over the schema's"
        );
        assert_eq!(conforms_to_openapi_3_1(&document), Ok(()));
    }

    #[test]
    fn a_fragment_may_be_json() {
        let json = r#"{"tags": [{"name": "Shipment", "description": "Boxes"}]}"#;

        let document = merged(json).expect("a document");

        assert_eq!(document["tags"][0]["description"], "Boxes");
    }

    #[test]
    fn a_yaml_merge_key_is_applied() {
        let document = merged(
            "components:\n  parameters:\n    A: &a {name: a, in: query, schema: {type: string}}\n    \
             B: {<<: *a, name: b}\n",
        )
        .expect("a document");

        assert_eq!(
            document["components"]["parameters"]["B"],
            json!({ "name": "b", "in": "query", "schema": { "type": "string" } })
        );
    }

    /// Each is a schema component, beside one named `Own`.
    #[test]
    fn a_reference_may_name_what_either_side_has() {
        for schema in [
            "{$ref: '#/components/schemas/Shipment'}",
            "{$ref: '#/components/schemas/Own'}",
            "{$ref: '#/paths/~1v2~1shipments~1%7Bid%7D/get/responses/200'}",
            "{$ref: 'https://example.org/shared.json#/Own'}",
            "{$ref: '#own'}",
            "{$id: 'https://example.org/a', $defs: {n: {type: string}}, $ref: '#/$defs/n'}",
            "{example: {$ref: a.json}, default: {$ref: b}, const: {$ref: c}, enum: [{$ref: d}]}",
            "{examples: [{$ref: a.json}]}",
            "{discriminator: {propertyName: p, mapping: {s: Own, t: '#/components/schemas/Own'}}}",
        ] {
            let fragment = format!(
                "components:\n  schemas:\n    Own: {{$anchor: own, type: string}}\n    Other: {schema}\n"
            );
            assert_eq!(merged(&fragment).err(), None, "`{schema}`");
        }
        let links = "components: {links: {A: {operationId: listShipments}, \
                     B: {operationRef: '#/paths/~1v2~1shipments/get'}}, \
                     examples: {E: {value: {$ref: a.json}}}}";
        assert_eq!(merged(links).err(), None);
    }

    /// A parameter may be part of a segment, as in a custom action's URL.
    #[test]
    fn a_path_that_differs_in_more_than_its_parameters_names_is_another_path() {
        let document =
            merged("paths: {'/v2/shipments/{id}:seal': {}, '/v2/shipments/{id}.pdf': {}}")
                .expect("a document");

        for path in [
            "/v2/shipments/{id}",
            "/v2/shipments/{id}:seal",
            "/v2/shipments/{id}.pdf",
        ] {
            assert!(document["paths"].get(path).is_some(), "`{path}`");
        }
    }

    #[test]
    fn a_fragment_that_makes_no_one_document_is_refused_for_what_is_wrong() {
        use FragmentError::*;
        let text = str::to_string;
        let not_a_mapping = |what: &str| NotAMapping(format!("the fragment's `{what}`"));
        let not_a_list = |what: &str| NotAList(format!("the fragment's `{what}`"));
        let field = |at: &str, name: &str| UnknownField {
            at: text(at),
            name: text(name),
        };
        let taken = |path: &str, taken: &str| PathTaken {
            path: text(path),
            taken: text(taken),
        };
        let nope = || Dangling(text("#/components/schemas/Nope"));
        for (fragment, error) in [
            ("", NotAMapping(text("the fragment"))),
            ("[]", NotAMapping(text("the fragment"))),
            ("paths: []", not_a_mapping("paths")),
            ("paths: {/x: }", not_a_mapping("/x")),
            ("paths: {/x: {get: 3}}", not_a_mapping("/x get")),
            ("webhooks: 3", not_a_mapping("webhooks")),
            ("webhooks: {a: 3}", not_a_mapping("a")),
            ("externalDocs: 3", not_a_mapping("externalDocs")),
            ("info: text", not_a_mapping("info")),
            ("info: {license: MIT}", not_a_mapping("info.license")),
            (
                "components: {schemas: []}",
                not_a_mapping("components.schemas"),
            ),
            (
                "components: {schemas: {A: text}}",
                not_a_mapping("components.schemas.A"),
            ),
            (
                "components: {responses: {A: true}}",
                not_a_mapping("components.responses.A"),
            ),
            ("servers: https://example.org", not_a_list("servers")),
            ("tags: {}", not_a_list("tags")),
            ("security: {token: []}", not_a_list("security")),
            ("security: [token]", not_a_mapping("security")),
            (
                "paths: {/x: {get: {security: {}}}}",
                not_a_list("/x get security"),
            ),
            ("openapi: 3.0.3", Version(text("3.0.3"))),
            ("openapi: '3.10.0'", Version(text("3.10.0"))),
            ("openapi: 3.1", NotText(text("openapi"))),
            ("info: {version: 2.0}", NotText(text("info.version"))),
            ("info: {description: 3}", NotText(text("info.description"))),
            ("jsonSchemaDialect: https://example.org/d", Dialect),
            ("path: {}", field("top level", "path")),
            ("info: {titel: x}", field("`info`", "titel")),
            (
                "components: {securitySchema: {}}",
                field("`components`", "securitySchema"),
            ),
            ("paths: {/x: {psot: {}}}", field("`/x`", "psot")),
            (
                "paths: {/x: {post: {operationID: a}}}",
                field("`/x post`", "operationID"),
            ),
            ("paths: {v2/x: {}}", PathWithNoSlash(text("v2/x"))),
            (
                "paths: {'/v2/shipments': {post: {}}}",
                taken("/v2/shipments", "/v2/shipments"),
            ),
            (
                "paths: {'/v2/shipments/{key}': {}}",
                taken("/v2/shipments/{key}", "/v2/shipments/{id}"),
            ),
            (
                "paths: {'/a/r-{x}': {}, '/a/r-{y}': {}}",
                taken("/a/r-{y}", "/a/r-{x}"),
            ),
            (
                "paths: {/x: {post: {operationId: listShipments}}}",
                OperationIdTaken(text("listShipments")),
            ),
            (
                "webhooks: {a: {post: {operationId: one}}, b: {put: {operationId: one}}}",
                OperationIdTaken(text("one")),
            ),
            (
                "components: {pathItems: {A: {get: {operationId: listShipments}}}}",
                OperationIdTaken(text("listShipments")),
            ),
            (
                "components: {callbacks: {A: {'{$url}': {post: {operationId: listShipments}}}}}",
                OperationIdTaken(text("listShipments")),
            ),
            (
                "paths: {/x: {post: {callbacks: {A: {'{$url}': {post: {security: [{t: []}]}}}}}}}",
                NoSecurityScheme(text("t")),
            ),
            ("security: [{token: []}]", NoSecurityScheme(text("token"))),
            (
                "paths: {/x: {post: {security: [{token: []}]}}}",
                NoSecurityScheme(text("token")),
            ),
            (
                "components: {schemas: {ShipmentInput: {}}}",
                ComponentTaken {
                    kind: text("schemas"),
                    name: text("ShipmentInput"),
                },
            ),
            (
                "components: {responses: {a b: {description: d}}}",
                ComponentName {
                    kind: text("responses"),
                    name: text("a b"),
                },
            ),
            (
                "components: {schemas: {A: {$ref: '#/components/schemas/Nope'}}}",
                nope(),
            ),
            (
                "components: {schemas: {A: {anyOf: [{$ref: '#/components/schemas/Nope'}]}}}",
                nope(),
            ),
            (
                "components: {schemas: {A: {$dynamicRef: '#/components/schemas/Nope'}}}",
                nope(),
            ),
            (
                "components: {schemas: {A: {properties: \
                 {discriminator: {$ref: '#/components/schemas/Nope'}}}}}",
                nope(),
            ),
            (
                "components: {schemas: {A: {properties: \
                 {default: {$ref: '#/components/schemas/Nope'}}}}}",
                nope(),
            ),
            (
                "components: {schemas: {A: {discriminator: {mapping: \
                 {s: '#/components/schemas/Nope'}}}}}",
                nope(),
            ),
            (
                "components: {schemas: {A: {discriminator: {mapping: {s: Nope}}}}}",
                nope(),
            ),
            (
                "components: {schemas: {A: {discriminator: {mapping: {s: 'other.yaml#/A'}}}}}",
                AnotherFile(text("other.yaml#/A")),
            ),
            (
                "components: {schemas: {A: {$ref: 'other.yaml#/A'}}}",
                AnotherFile(text("other.yaml#/A")),
            ),
            (
                "components: {schemas: {A: {$ref: '#/%zz'}}}",
                Dangling(text("#/%zz")),
            ),
            (
                "components: {schemas: {A: {$ref: '#a'}}}",
                Dangling(text("#a")),
            ),
            (
                "components: {links: {A: {operationRef: '#/paths/~1x/get'}}}",
                Dangling(text("#/paths/~1x/get")),
            ),
            (
                "components: {links: {A: {operationId: nope}}}",
                NoOperation(text("nope")),
            ),
        ] {
            assert_eq!(merged(fragment).err(), Some(error), "{fragment}");
        }
    }

    #[test]
    fn an_extension_is_kept_wherever_openapi_takes_one() {
        let document = merged(
            "x-owner: depot\npaths: {x-note: 1, /x: {x-a: 1, get: {x-b: 2}}}\n\
             components: {x-kind: {b c: 1}, callbacks: {C: {x-c: 3}}}\ninfo: {x-id: 7}\n",
        )
        .expect("a document");

        assert_eq!(
            (
                &document["x-owner"],
                &document["paths"]["x-note"],
                &document["paths"]["/x"],
                &document["components"]["x-kind"],
                &document["info"]["x-id"]
            ),
            (
                &json!("depot"),
                &json!(1),
                &json!({ "x-a": 1, "get": { "x-b": 2 } }),
                &json!({ "b c": 1 }),
                &json!(7)
            )
        );
    }

    /// YAML takes `200` and `'200'` for two keys, and JSON for one.
    #[test]
    fn a_fragment_that_cannot_be_read_is_an_error_naming_the_file() {
        let missing = read_fragment(Path::new("no/such/extra.yaml")).expect_err("no file");
        let twice = read("info: {}\ninfo: {}\n").expect_err("one key twice");
        let status = read("a: [{200: {}, '200': {}}]").expect_err("one status twice");

        assert!(status.to_string().contains("`200`"), "{status}");
        for error in [missing, twice, status] {
            assert!(error.to_string().contains("extra.yaml"), "{error}");
        }
    }
}
