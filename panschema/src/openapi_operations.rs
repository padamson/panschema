//! The operations of a service over a schema's records, for the OpenAPI
//! output: the paths of each resource, and the components only they use.
//!
//! A resource is a class whose identified records a `tree_root`, or another
//! resource, holds in a collection. Its URL is the root's prefix and the name
//! of each slot on the way to it, so no plural is guessed. A root is served
//! only when the manifest asks. The conventions (client-chosen
//! identifiers, `PUT` to create and to update, `If-Match` against the
//! record's revision, problem+json errors) are described in
//! `docs/features/66-operations-in-the-openapi-output.md`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::casing::{pascal_case, snake_case};
use crate::json_schema_writer::{Projection, class_range, defined, id_optional_def};
use crate::linkml::SchemaDefinition;
use crate::linkml_resolve::{
    Holding, InliningHolders, camelcase, holding, is_inlined, resolve_effective_slots,
};
use crate::manifest::{Operation, OperationsConfig, is_url_segment};
use crate::openapi_writer::{components, visit_refs};
use crate::server_assigned::{ServerAssigned, server_assigned_slots};

/// Why a schema and a manifest's `operations` section describe no document.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum OperationsError {
    #[error("`operations.roots` names `{0}`, which is not a `tree_root` class of the schema")]
    NotARoot(String),
    #[error(
        "`operations.resources` names `{0}`, which is not a resource: a class with an identifier, \
         whose records a root or another resource holds in a collection"
    )]
    NotAResource(String),
    #[error(
        "`operations.resources` names `{0}`, which is a `tree_root`; what a service does with the \
         root record itself goes in `operations.roots.{0}`"
    )]
    RootAsResource(String),
    #[error(
        "{defined} would be the component `{component}`, which the operations add to the \
         document; rename it"
    )]
    ComponentNameTaken { defined: String, component: String },
    #[error(
        "`{first}` and `{second}` would share the URL `{url}`; give their roots different prefixes, or \
         rename a slot or a class"
    )]
    SharedUrl {
        url: String,
        first: String,
        second: String,
    },
    #[error(
        "`{first}` and `{second}` would share the operation id `{id}`; rename a slot or a class"
    )]
    SharedOperationId {
        id: String,
        first: String,
        second: String,
    },
    #[error(
        "the URL of `{holder}` would name two parameters `{parameter}`; rename an identifier or a \
         class"
    )]
    SharedParameter { holder: String, parameter: String },
    #[error("`{0}` cannot be part of a URL as it is written")]
    NotAUrlSegment(String),
    #[error("{0}")]
    Root(String),
}

/// A class whose records a URL can name: those a root or another resource
/// holds in one collection, or the root record itself.
struct Resource<'s> {
    /// The classes that hold it, the root first. Empty for a root.
    holders: Vec<&'s str>,
    /// The slot of each holder that leads to it.
    slots: Vec<String>,
    /// The URL of its collection, or of a root's one record, after the
    /// root's prefix.
    url: String,
    /// The parameter in `url` for each holder but the root.
    parameters: Vec<Parameter>,
    class: &'s str,
    /// The component that describes one of its records.
    component: String,
    /// The slot whose value names a record in a URL. None for a root, since
    /// a request acts for one root record.
    identifier: Option<String>,
    /// Whether the server keeps a revision, and so an `ETag`, of a record.
    revisioned: bool,
    operations: BTreeSet<Operation>,
}

/// A part of a URL that holds the identifier of a record.
#[derive(Clone)]
struct Parameter {
    name: String,
    /// The component of the record, and its property for the identifier.
    component: String,
    identifier: String,
}

impl<'s> Resource<'s> {
    fn new(schema: &SchemaDefinition, class: &'s str) -> Self {
        Resource {
            holders: Vec::new(),
            slots: Vec::new(),
            url: format!("/{}", snake_case(&identifier_part(class))),
            parameters: Vec::new(),
            class,
            component: camelcase(class),
            identifier: None,
            revisioned: server_assigned_slots(schema, class)
                .values()
                .any(|assigned| *assigned == ServerAssigned::Revision),
            operations: Operation::ALL.into(),
        }
    }

    /// The `class` records, named by `identifier`, in this one's `slot`.
    fn part(
        &self,
        schema: &SchemaDefinition,
        slot: String,
        class: &'s str,
        identifier: String,
    ) -> Self {
        let mut part = Resource::new(schema, class);
        part.parameters = self.parameters.clone();
        let holder = snake_case(&identifier_part(self.class));
        part.url = match self.own_parameter(|own| format!("{holder}_{own}")) {
            Some(own) => {
                let url = format!("{}/{{{}}}/{slot}", self.url, own.name);
                part.parameters.push(own);
                url
            }
            None => format!("/{slot}"),
        };
        part.holders = [self.holders.as_slice(), &[self.class]].concat();
        part.slots = [self.slots.as_slice(), &[slot]].concat();
        part.identifier = Some(identifier);
        part
    }

    fn root(&self) -> &'s str {
        self.holders.first().copied().unwrap_or(self.class)
    }

    /// The root and the slots that lead to the records, as a message names
    /// them.
    fn place(&self) -> String {
        let slots = self.slots.iter().map(String::as_str);
        std::iter::once(self.root())
            .chain(slots)
            .collect::<Vec<_>>()
            .join(".")
    }

    fn offers(&self, operation: Operation) -> bool {
        self.operations.contains(&operation)
    }

    /// Whether a record beneath another holds it, which may not exist.
    fn is_beneath_a_record(&self) -> bool {
        !self.parameters.is_empty()
    }

    /// The parameter `name` that holds its own identifier. None for a root.
    fn own_parameter(&self, name: impl FnOnce(&str) -> String) -> Option<Parameter> {
        let identifier = self.identifier.as_ref()?;
        Some(Parameter {
            name: name(identifier),
            component: self.component.clone(),
            identifier: identifier.clone(),
        })
    }

    /// Whether one of `all` with operations is this resource, or has a URL
    /// that goes through its records.
    fn is_on_a_url(&self, all: &[Resource<'_>]) -> bool {
        let goes_through = |other: &Resource<'_>| {
            self.identifier.is_some()
                && other.root() == self.root()
                && other.slots.starts_with(&self.slots)
        };
        !self.operations.is_empty()
            || all
                .iter()
                .any(|other| !other.operations.is_empty() && goes_through(other))
    }

    /// The URL of one record, after the root's prefix.
    fn item_url(&self) -> String {
        match &self.identifier {
            Some(identifier) => format!("{}/{{{identifier}}}", self.url),
            None => self.url.clone(),
        }
    }

    /// Each of its URLs after the root's prefix, with the parameters it names
    /// and the methods it takes.
    fn paths(&self, ids: &OperationIds) -> Vec<(String, Vec<Parameter>, Map<String, Value>)> {
        let mut parameters = self.parameters.clone();
        let collection = (
            self.url.clone(),
            parameters.clone(),
            collection_methods(self, ids),
        );
        parameters.extend(self.own_parameter(str::to_string));
        let item = (self.item_url(), parameters, item_methods(self, ids));
        let mut paths = vec![collection, item];
        paths.retain(|(_, _, methods)| !methods.is_empty());
        paths
    }
}

impl Parameter {
    /// The parameter, typed as the record's own property for the slot, so
    /// the two read alike.
    fn describe(&self, records: &Value) -> Value {
        json!({
            "name": self.name,
            "in": "path",
            "required": true,
            "schema": records[&self.component]["properties"][&self.identifier]
        })
    }
}

/// Add to `document` the paths of every resource and the components they use.
pub(crate) fn add_operations(
    document: &mut Value,
    schema: &SchemaDefinition,
    config: &OperationsConfig,
) -> Result<(), OperationsError> {
    let resources = offered(schema, config)?;
    let paths = paths(&resources, config, &document["components"]["schemas"])?;

    let schemas = document["components"]["schemas"]
        .as_object_mut()
        .expect("the document has component schemas");
    let mut added = request_components(schemas, schema, &resources);
    for resource in &resources {
        let component = &resource.component;
        if resource.offers(Operation::List) {
            added.insert(format!("{component}Page"), page(component));
        }
        let can_be_stale = resource.offers(Operation::Update) || resource.offers(Operation::Delete);
        if resource.revisioned && can_be_stale {
            added.insert(format!("{component}Stale"), stale(component));
        }
    }
    if !paths.is_empty() {
        added.insert("Problem".to_string(), problem());
    }
    if let Some(component) = added.keys().find(|name| schemas.contains_key(*name)) {
        let record = component
            .strip_suffix(&id_optional_def(""))
            .unwrap_or(component);
        let taken_by = defined(schema)
            .find(|defined| defined.def_name() == record)
            .expect("each of the document's own components describes a class or an enum");
        return Err(OperationsError::ComponentNameTaken {
            defined: taken_by.to_string(),
            component: component.clone(),
        });
    }
    schemas.extend(added);
    document["paths"] = Value::Object(paths);
    Ok(())
}

/// The schema's resources and the roots `config` serves, each with the
/// operations `config` gives it.
fn offered<'s>(
    schema: &'s SchemaDefinition,
    config: &OperationsConfig,
) -> Result<Vec<Resource<'s>>, OperationsError> {
    config.check_roots().map_err(OperationsError::Root)?;
    let (mut resources, _) = resources(schema);
    for (name, entry) in &config.resources {
        let mut named = resources.iter_mut().filter(|r| r.class == name).peekable();
        if named.peek().is_none() {
            let is_root = schema.classes.get(name).is_some_and(|c| c.tree_root);
            return Err(if is_root {
                OperationsError::RootAsResource(name.clone())
            } else {
                OperationsError::NotAResource(name.clone())
            });
        }
        named.for_each(|resource| resource.operations = entry.operations.clone());
    }
    for (name, entry) in &config.roots {
        let Some((root, _)) = schema
            .classes
            .get_key_value(name)
            .filter(|(_, class)| class.tree_root)
        else {
            return Err(OperationsError::NotARoot(name.clone()));
        };
        let mut root = Resource::new(schema, root);
        root.operations = entry.operations.clone();
        resources.push(root);
    }
    Ok(resources)
}

/// The document's paths, refused where two would be one or a URL could not
/// be written.
fn paths(
    resources: &[Resource<'_>],
    config: &OperationsConfig,
    records: &Value,
) -> Result<Map<String, Value>, OperationsError> {
    let mut paths = Map::new();
    let mut held_at: BTreeMap<String, String> = BTreeMap::new();
    let mut named: BTreeMap<String, String> = BTreeMap::new();
    for resource in resources {
        if !resource.is_on_a_url(resources) {
            continue;
        }
        let holders = resource.parameters.iter().map(|p| &p.identifier);
        let mut names = (resource.slots.iter().chain(&resource.identifier)).chain(holders);
        if let Some(name) = names.find(|name| !is_url_segment(name)) {
            return Err(OperationsError::NotAUrlSegment(name.clone()));
        }
        let prefix = config
            .roots
            .get(resource.root())
            .map_or("", |root| root.prefix.as_str());
        // Whichever methods it offers: one class listed at a URL whose records
        // are read as another's is no collection.
        for url in [resource.url.clone(), resource.item_url()] {
            let url = format!("{prefix}{url}");
            let place = resource.place();
            match held_at.insert(without_names(&url), place.clone()) {
                Some(first) if first != place => {
                    return Err(OperationsError::SharedUrl {
                        url,
                        first,
                        second: place,
                    });
                }
                _ => {}
            }
        }
        let ids = OperationIds::of(resource, resources);
        for (url, parameters, mut path) in resource.paths(&ids) {
            let mut seen = BTreeSet::new();
            if let Some(twice) = parameters.iter().find(|p| !seen.insert(&p.name)) {
                return Err(OperationsError::SharedParameter {
                    holder: resource.place(),
                    parameter: twice.name.clone(),
                });
            }
            for id in path.values().filter_map(|m| m["operationId"].as_str()) {
                if let Some(first) = named.insert(id.to_string(), resource.place()) {
                    return Err(OperationsError::SharedOperationId {
                        id: id.to_string(),
                        first,
                        second: resource.place(),
                    });
                }
            }
            if !parameters.is_empty() {
                let described = parameters.iter().map(|p| p.describe(records)).collect();
                path.insert("parameters".to_string(), Value::Array(described));
            }
            paths.insert(format!("{prefix}{url}"), Value::Object(path));
        }
    }
    Ok(paths)
}

/// `url` with its parameters unnamed: OpenAPI takes two URLs that differ
/// only in what they call a parameter for one.
pub(crate) fn without_names(url: &str) -> String {
    let mut parts = url.split('{');
    let mut unnamed = parts.next().unwrap_or_default().to_string();
    for part in parts {
        unnamed.push_str("{}");
        unnamed.push_str(part.split_once('}').map_or("", |(_, rest)| rest));
    }
    unnamed
}

/// One sentence per slot whose records get no paths, naming their class and
/// why, or one for the schema where its roots hold no records at all and
/// `config` serves none of them. A class that holds itself gets one sentence,
/// wherever it is held, and a part with no identifier gets none, since it is
/// served with its holder.
pub fn classes_without_operations(
    schema: &SchemaDefinition,
    config: &OperationsConfig,
) -> Vec<String> {
    let (resources, mut left_out) = resources(schema);
    let serves_a_root = config.roots.values().any(|r| !r.operations.is_empty());
    if resources.is_empty() && left_out.is_empty() && !serves_a_root {
        let reason = if schema.classes.values().any(|class| class.tree_root) {
            "no `tree_root` class holds a collection of records"
        } else {
            "no class is a `tree_root`, which holds the records a service serves"
        };
        left_out.push(format!("the schema gets no paths: {reason}"));
    }
    left_out
}

/// The resources the schema's roots hold, and a sentence for each record they
/// hold that is none.
fn resources(schema: &SchemaDefinition) -> (Vec<Resource<'_>>, Vec<String>) {
    let mut walk = Walk {
        schema,
        holders: InliningHolders::new(schema),
        resources: Vec::new(),
        left_out: Vec::new(),
        unnamed: BTreeSet::new(),
    };
    for (root, _) in schema.classes.iter().filter(|(_, c)| c.tree_root) {
        walk.parts_of(root, Some(&Resource::new(schema, root)));
    }
    (walk.resources, walk.left_out)
}

/// A walk from the roots down through the records each record holds.
struct Walk<'s> {
    schema: &'s SchemaDefinition,
    holders: InliningHolders<'s>,
    resources: Vec<Resource<'s>>,
    left_out: Vec<String>,
    /// The classes already walked as held where no URL names their records.
    unnamed: BTreeSet<&'s str>,
}

impl<'s> Walk<'s> {
    /// Visit what each slot of `holder` holds, where `place` is the holder as
    /// a resource, or `None` where no URL names its records.
    fn parts_of(&mut self, holder: &'s str, place: Option<&Resource<'s>>) {
        let schema = self.schema;
        let held_by_a_root = place.is_some_and(|place| place.holders.is_empty());
        let mut collections: BTreeMap<&'s str, Vec<Resource<'s>>> = BTreeMap::new();
        for (name, slot) in resolve_effective_slots(&schema.classes[holder], schema) {
            if !slot.any_of.is_empty() {
                let branches = slot.any_of.iter().filter_map(|b| b.range.as_ref());
                for (class, range) in branches.filter_map(|r| schema.classes.get_key_value(r)) {
                    let slots = resolve_effective_slots(range, schema);
                    if !is_inlined(&slot, &slots) {
                        continue;
                    }
                    if held_by_a_root || slots.values().any(|slot| slot.identifier) {
                        self.leave_out(format!(
                            "the records in `{name}` on `{holder}` get no paths: the slot ranges \
                             over an `any_of` of classes"
                        ));
                    }
                    self.parts_of_unnamed(class);
                }
                continue;
            }
            let Some((class, range)) = class_range(&slot, schema) else {
                continue;
            };
            let slots = resolve_effective_slots(range, schema);
            let holds = holding(&slot, &slots);
            if matches!(holds, Holding::Reference(_)) {
                continue;
            }
            let identifier = slots.iter().find(|(_, slot)| slot.identifier);
            let reason = match (identifier, place) {
                // Served as part of the record that holds it.
                (None, _) if !held_by_a_root => None,
                _ if self.holders.of(class).contains(class) => {
                    self.leave_out(format!(
                        "`{class}` gets no paths: it holds itself, so its URLs would have no end"
                    ));
                    None
                }
                (_, None) => Some(format!("a `{holder}` has no URL of its own")),
                _ if holds == Holding::Record => {
                    Some("the slot holds one record, not a collection".to_string())
                }
                _ if range.is_abstract_or_mixin() => {
                    Some("the class is abstract, and has no records of its own".to_string())
                }
                (None, _) => Some("they have no identifier for a URL to name".to_string()),
                (Some((identifier, _)), Some(place)) => {
                    let part = place.part(schema, name, class, identifier.clone());
                    collections.entry(class).or_default().push(part);
                    continue;
                }
            };
            if let Some(reason) = reason {
                self.leave_out(format!(
                    "the `{class}` records in `{name}` on `{holder}` get no paths: {reason}"
                ));
            }
            self.parts_of_unnamed(class);
        }
        for (class, held) in collections {
            let held = match <[_; 1]>::try_from(held) {
                Ok([part]) => {
                    // Ahead of its parts, so a clash names the outermost two.
                    let before = self.resources.len();
                    self.parts_of(class, Some(&part));
                    self.resources.insert(before, part);
                    continue;
                }
                Err(held) => held,
            };
            let slots: Vec<_> = held
                .iter()
                .filter_map(|part| part.slots.last())
                .map(|slot| format!("`{slot}`"))
                .collect();
            self.leave_out(format!(
                "the `{class}` records in {} on `{holder}` get no paths: they are in more \
                 than one collection",
                slots.join(" and ")
            ));
            self.parts_of_unnamed(class);
        }
    }

    /// Visit the parts of a `class` record that no URL names, once however
    /// many places hold one.
    fn parts_of_unnamed(&mut self, class: &'s str) {
        if self.unnamed.insert(class) {
            self.parts_of(class, None);
        }
    }

    /// Add `sentence`, unless the walk came this way before.
    fn leave_out(&mut self, sentence: String) {
        if !self.left_out.contains(&sentence) {
            self.left_out.push(sentence);
        }
    }
}

/// The `operationId` of each of a resource's operations, unique in the
/// document because generators name functions by them.
struct OperationIds {
    list: String,
    /// What follows `read`, `put` and `delete`.
    record: String,
}

impl OperationIds {
    /// The slot names the listing and the class the rest. Where a resource
    /// held elsewhere would take the same, the names of its nearest holders
    /// go before both, as few as tell the two apart.
    fn of(resource: &Resource<'_>, all: &[Resource<'_>]) -> Self {
        let collection = |r: &Resource<'_>| r.slots.last().map(|slot| identifier_part(slot));
        let (class, slot) = (identifier_part(resource.class), collection(resource));
        let alike: Vec<_> = all
            .iter()
            .filter(|other| other.holders != resource.holders)
            .filter(|other| {
                identifier_part(other.class) == class
                    || (slot.is_some() && collection(other) == slot)
            })
            .collect();
        let nearest = |r: &Resource<'_>, count: usize| -> String {
            let skipped = r.holders.len().saturating_sub(count);
            r.holders[skipped..]
                .iter()
                .map(|h| identifier_part(h))
                .collect()
        };
        let all_holders = resource.holders.len();
        let count = (0..all_holders)
            .find(|&count| {
                let name = nearest(resource, count);
                alike.iter().all(|other| nearest(other, count) != name)
            })
            .unwrap_or(all_holders);
        let holders = nearest(resource, count);
        OperationIds {
            list: format!("list{holders}{}", slot.unwrap_or_default()),
            record: format!("{holders}{class}"),
        }
    }
}

/// `name` as part of an identifier: its words, each capitalized, without the
/// spaces and punctuation between them.
fn identifier_part(name: &str) -> String {
    pascal_case(&name.replace(|c: char| !c.is_alphanumeric(), "_"))
}

/// What the URL of the collection itself offers.
fn collection_methods(resource: &Resource<'_>, ids: &OperationIds) -> Map<String, Value> {
    let class = resource.class;
    let mut methods = Map::new();
    if !resource.offers(Operation::List) {
        return methods;
    }
    let mut responses = json!({
        "200": {
            "description": "A page of records, in the order of their identifiers",
            "content": content("application/json", &format!("{}Page", resource.component))
        },
        "400": problem_response("A query parameter does not fit its schema")
    });
    if resource.is_beneath_a_record() {
        responses["404"] =
            problem_response("There is no record to hold them, or the caller may not see it");
    }
    methods.insert(
        "get".to_string(),
        json!({
            "operationId": ids.list,
            "tags": [class],
            "summary": format!("List each {class}, a page at a time"),
            "parameters": [
                {
                    "name": "cursor",
                    "in": "query",
                    "description": "Where the page starts: the `next_cursor` of the page before",
                    "schema": { "type": "string" }
                },
                {
                    "name": "limit",
                    "in": "query",
                    "description": "The most records to return",
                    "schema": { "type": "integer", "minimum": 1 }
                }
            ],
            "responses": responses
        }),
    );
    methods
}

/// What the URL of one record offers.
fn item_methods(resource: &Resource<'_>, ids: &OperationIds) -> Map<String, Value> {
    let (class, record) = (resource.class, &ids.record);
    let missing = problem_response("There is no such record, or the caller may not see it");
    let mut methods = Map::new();
    if resource.offers(Operation::Read) {
        methods.insert(
            "get".to_string(),
            json!({
                "operationId": format!("read{record}"),
                "tags": [class],
                "summary": format!("Read one {class}"),
                "responses": { "200": stored(resource, "The record"), "404": missing }
            }),
        );
    }
    let (creates, updates) = (
        resource.offers(Operation::Create),
        resource.offers(Operation::Update),
    );
    if creates || updates {
        methods.insert("put".to_string(), put(resource, ids, creates, updates));
    }
    if resource.offers(Operation::Delete) {
        let mut responses = json!({
            "204": { "description": "The record is deleted" },
            "404": missing,
            "409": problem_response("Another record still refers to this one"),
            "428": problem_response("`If-Match` does not say which record is meant")
        });
        if resource.revisioned {
            responses["412"] = changed(resource);
        }
        methods.insert(
            "delete".to_string(),
            json!({
                "operationId": format!("delete{record}"),
                "tags": [class],
                "summary": format!("Delete one {class}"),
                "parameters": [if_match(resource, true, "The record to delete")],
                "responses": responses
            }),
        );
    }
    methods
}

/// The one method that creates a record and updates it, where the resource
/// offers either.
fn put(resource: &Resource<'_>, ids: &OperationIds, creates: bool, updates: bool) -> Value {
    let class = resource.class;
    let (summary, succeeded) = match (creates, updates) {
        (true, true) => (
            format!("Create a {class}, or update it with `If-Match`"),
            "The record as updated, or as an identical create had already stored it",
        ),
        (true, false) => (
            format!("Create a {class}"),
            "The record as an identical request had already stored it",
        ),
        (false, _) => (format!("Update a {class}"), "The record as updated"),
    };
    let mut responses = json!({
        "200": stored(resource, succeeded),
        "400": problem_response("The body is not JSON"),
        "409": problem_response("The identifier or a unique key is taken"),
        "422": problem_response("The body does not fit its schema, or the record breaks a rule")
    });
    let mut description = Vec::new();
    if resource.identifier.is_some() {
        description.push("The identifier in the body and the one in the URL are the same.");
    }
    if creates {
        responses["201"] = stored(resource, "The record as created");
    }
    if updates || resource.is_beneath_a_record() {
        responses["404"] =
            problem_response("There is no such record, or the caller may not see it");
    }
    if updates {
        description.push("An update leaves out the identified parts the record holds.");
        responses["428"] = problem_response(
            "The record exists and differs, and `If-Match` does not say which is meant",
        );
        if resource.revisioned {
            responses["412"] = changed(resource);
        }
    }
    let mut put = json!({
        "operationId": format!("put{}", ids.record),
        "tags": [class],
        "summary": summary,
        "requestBody": {
            "required": true,
            "content": content("application/json", &request_name(&resource.component))
        },
        "responses": responses
    });
    if !description.is_empty() {
        put["description"] = json!(description.join(" "));
    }
    if updates {
        let meaning = if creates {
            "Left out to create; to update"
        } else {
            "The record to update"
        };
        put["parameters"] = json!([if_match(resource, !creates, meaning)]);
    }
    put
}

/// The header that says which stored version a request means.
fn if_match(resource: &Resource<'_>, required: bool, meaning: &str) -> Value {
    let (value, schema) = if resource.revisioned {
        ("the record's `ETag`", json!({ "type": "string" }))
    } else {
        (
            "`*`, since the record has no revision",
            json!({ "type": "string", "const": "*" }),
        )
    };
    let mut parameter = json!({
        "name": "If-Match",
        "in": "header",
        "description": format!("{meaning}: {value}"),
        "schema": schema
    });
    if required {
        parameter["required"] = json!(true);
    }
    parameter
}

/// A response that carries the record.
fn stored(resource: &Resource<'_>, description: &str) -> Value {
    with_etag(
        resource,
        json!({
            "description": description,
            "content": content("application/json", &resource.component)
        }),
    )
}

/// The response to an `If-Match` that names an older revision.
fn changed(resource: &Resource<'_>) -> Value {
    with_etag(
        resource,
        json!({
            "description": "`If-Match` is stale; the current record is in the body",
            "content": content("application/problem+json", &format!("{}Stale", resource.component))
        }),
    )
}

/// `response`, with the record's `ETag` where it has a revision.
fn with_etag(resource: &Resource<'_>, mut response: Value) -> Value {
    if resource.revisioned {
        response["headers"] = json!({
            "ETag": {
                "description": "The record's revision, to send back as `If-Match`",
                "required": true,
                "schema": { "type": "string" }
            }
        });
    }
    response
}

fn problem_response(description: &str) -> Value {
    json!({
        "description": description,
        "content": content("application/problem+json", "Problem")
    })
}

/// A body of `media` type holding the component `name`.
fn content(media: &str, name: &str) -> Value {
    json!({ media: { "schema": { "$ref": component_ref(name) } } })
}

fn component_ref(name: &str) -> String {
    format!("{COMPONENTS}{name}")
}

const COMPONENTS: &str = "#/components/schemas/";

/// One page of a listing.
fn page(component: &str) -> Value {
    json!({
        "type": "object",
        "properties": {
            "items": { "type": "array", "items": { "$ref": component_ref(component) } },
            "next_cursor": {
                "type": ["string", "null"],
                "description": "The `cursor` of the next page; absent on the last"
            }
        },
        "required": ["items"],
        "additionalProperties": false
    })
}

/// The members RFC 9457 gives a problem; an API may add others.
fn problem() -> Value {
    json!({
        "type": "object",
        "description": "What went wrong, as RFC 9457 describes a problem",
        "properties": {
            "type": { "type": "string", "format": "uri-reference" },
            "title": { "type": "string" },
            "status": { "type": "integer" },
            "detail": { "type": "string" },
            "instance": { "type": "string", "format": "uri-reference" }
        }
    })
}

/// The problem a stale `If-Match` gets, with the record as it is now.
fn stale(component: &str) -> Value {
    let mut stale = problem();
    stale["description"] = json!("The problem, and the record as it is now");
    stale["properties"]["current"] = json!({ "$ref": component_ref(component) });
    stale["required"] = json!(["current"]);
    stale
}

/// The components the requests need beside the records' own: one per
/// resource that takes a request, and one per part a request holds that
/// differs from the record.
fn request_components(
    records: &Map<String, Value>,
    schema: &SchemaDefinition,
    resources: &[Resource<'_>],
) -> Map<String, Value> {
    let mut requests: BTreeMap<String, (Value, BTreeSet<String>)> =
        components(schema, Projection::Request)
            .into_iter()
            .map(|(name, request)| {
                let held = component_refs(&request);
                (name, (request, held))
            })
            .collect();

    let sent: Vec<String> = resources
        .iter()
        .filter(|r| r.offers(Operation::Create) || r.offers(Operation::Update))
        .map(|r| r.component.clone())
        .collect();
    let mut differ: BTreeSet<String> = requests
        .iter()
        .filter(|(name, (request, _))| records.get(*name) != Some(request))
        .map(|(name, _)| name.clone())
        .chain(sent.iter().cloned())
        .collect();
    // A component that holds one that differs differs too.
    let mut unvisited: Vec<String> = differ.iter().cloned().collect();
    while let Some(part) = unvisited.pop() {
        for (name, (_, held)) in &requests {
            if held.contains(&part) && differ.insert(name.clone()) {
                unvisited.push(name.clone());
            }
        }
    }

    let mut added = Map::new();
    let mut reached = sent;
    while let Some(name) = reached.pop() {
        if !differ.contains(&name) {
            continue;
        }
        let Some((mut request, held)) = requests.remove(&name) else {
            continue;
        };
        reached.extend(held);
        visit_refs(&mut request, &mut |target| {
            if let Some(held) = target
                .strip_prefix(COMPONENTS)
                .filter(|held| differ.contains(*held))
            {
                *target = component_ref(&request_name(held));
            }
        });
        added.insert(request_name(&name), request);
    }
    added
}

/// The name of the request's component beside the record's `name`.
fn request_name(name: &str) -> String {
    match name.strip_suffix(&id_optional_def("")) {
        Some(record) => id_optional_def(&format!("{record}Input")),
        None => format!("{name}Input"),
    }
}

/// The names of the components `value` refers to.
fn component_refs(value: &Value) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    visit_refs(&mut value.clone(), &mut |target| {
        found.extend(target.strip_prefix(COMPONENTS).map(str::to_string));
    });
    found
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::manifest::RootOperations;
    use crate::openapi_writer::OpenApiWriter;

    pub(crate) const DEPOT: &str = include_str!("../tests/fixtures/depot_service.yaml");
    const OPENAPI_3_1: &str = include_str!("../tests/fixtures/openapi-3.1-2022-10-07.schema.json");

    pub(crate) fn schema(text: &str) -> SchemaDefinition {
        let mut schema: SchemaDefinition = serde_norway::from_str(text).expect("schema");
        crate::linkml_resolve::materialize_default_range(&mut schema);
        schema
    }

    fn config(toml: &str) -> OperationsConfig {
        toml::from_str(toml).expect("operations")
    }
    /// The operations of a service whose `Depot` paths begin with `/v2`.
    fn v2() -> OperationsConfig {
        config("[roots.Depot]\nprefix = \"/v2\"\n")
    }

    fn try_document(text: &str, config: OperationsConfig) -> Result<Value, String> {
        OpenApiWriter::new()
            .with_operations(config)
            .document(&schema(text))
            .map_err(|e| e.to_string())
    }

    fn document(text: &str) -> Value {
        try_document(text, OperationsConfig::default()).expect("a document")
    }

    fn depot() -> Value {
        try_document(DEPOT, v2()).expect("a document")
    }

    /// A schema with one root, `R`, holding `items`, and these classes.
    fn holding(root_slots: &str, classes: &str) -> String {
        format!(
            "id: https://example.org/r\nname: r\ndefault_range: string\nclasses:\n  R:\n    \
             tree_root: true\n    attributes:\n{root_slots}{classes}"
        )
    }

    const ITEM: &str = "  Item:\n    attributes:\n      id: {identifier: true}\n";
    const ITEMS: &str = "      items: {range: Item, multivalued: true, inlined_as_list: true}\n";

    /// `slot`, holding a list of `class` records.
    fn list_of(slot: &str, class: &str) -> String {
        format!("      {slot}: {{range: {class}, multivalued: true, inlined_as_list: true}}\n")
    }
    /// An identified class with these slots besides.
    fn identified(class: &str, slots: &str) -> String {
        format!("  {class}:\n    attributes:\n      id: {{identifier: true}}\n{slots}")
    }
    pub(crate) fn conforms_to_openapi_3_1(document: &Value) -> Result<(), String> {
        let official: Value = serde_json::from_str(OPENAPI_3_1).expect("the official schema");
        jsonschema::validator_for(&official)
            .expect("the official schema compiles")
            .validate(document)
            .map_err(|e| format!("{e} at {}", e.instance_path()))
    }

    fn refs(value: &Value, found: &mut BTreeSet<String>) {
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    match value {
                        Value::String(target) if key == "$ref" => {
                            found.insert(target.clone());
                        }
                        _ => refs(value, found),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| refs(item, found)),
            _ => {}
        }
    }

    /// A validator of the document's component `name`.
    fn component(document: &Value, name: &str) -> jsonschema::Validator {
        jsonschema::validator_for(&json!({
            "$ref": format!("#/components/schemas/{name}"),
            "components": document["components"],
        }))
        .expect("the component compiles")
    }

    #[test]
    fn the_document_conforms_to_the_openapi_initiatives_own_schema() {
        let document = depot();

        assert_eq!(conforms_to_openapi_3_1(&document), Ok(()));
        let mut undescribed = document.clone();
        undescribed["paths"]["/v2/shipments"]["get"]["responses"]["200"]
            .as_object_mut()
            .expect("a response")
            .remove("description");
        assert!(
            conforms_to_openapi_3_1(&undescribed).is_err(),
            "the validator refuses a response with no description"
        );
    }

    /// OpenAPI's own schema takes any object for a component, so each is
    /// checked against the dialect it is written in.
    #[test]
    fn every_component_is_a_json_schema() {
        let document = depot();
        let schemas = document["components"]["schemas"]
            .as_object()
            .expect("components");

        assert!(schemas.contains_key("ShipmentPage"), "{schemas:?}");
        for (name, schema) in schemas {
            assert!(
                jsonschema::draft202012::meta::is_valid(schema),
                "`{name}`: {schema}"
            );
        }
        assert_eq!(
            (
                &schemas["Shipment"]["properties"]["state"],
                &schemas["ShipmentInput"]["properties"]["state"]
            ),
            (
                &json!({ "$ref": "#/components/schemas/StateEnum" }),
                &json!({ "$ref": "#/components/schemas/StateEnum" })
            ),
            "a request and a record share the enum's one component"
        );
    }

    #[test]
    fn every_reference_in_the_document_names_something_in_it() {
        let document = depot();
        let mut found = BTreeSet::new();
        refs(&document, &mut found);

        let dangling: Vec<_> = found
            .iter()
            .filter(|r| {
                r.strip_prefix('#')
                    .and_then(|pointer| document.pointer(pointer))
                    .is_none()
            })
            .collect();

        assert!(
            found.contains("#/components/schemas/ShipmentInput"),
            "{found:?}"
        );
        assert_eq!(dangling, Vec::<&String>::new());
    }

    /// (method, operationId, parameters, statuses) of each operation at `path`.
    fn operations(document: &Value, path: &str) -> Vec<(String, String, Vec<String>, Vec<String>)> {
        document["paths"][path]
            .as_object()
            .unwrap_or_else(|| panic!("`{path}` is in {}", document["paths"]))
            .iter()
            .filter(|(key, _)| *key != "parameters")
            .map(|(method, operation)| {
                assert_eq!(operation["tags"].as_array().map(Vec::len), Some(1));
                let shared = document["paths"][path]["parameters"].as_array();
                let own = operation["parameters"].as_array();
                (
                    method.clone(),
                    operation["operationId"]
                        .as_str()
                        .expect("an id")
                        .to_string(),
                    shared
                        .into_iter()
                        .chain(own)
                        .flatten()
                        .map(|p| {
                            let required = p["required"] == json!(true);
                            format!(
                                "{} {}{}",
                                p["in"].as_str().expect("a place"),
                                p["name"].as_str().expect("a name"),
                                if required { "!" } else { "" }
                            )
                        })
                        .collect(),
                    operation["responses"]
                        .as_object()
                        .expect("responses")
                        .keys()
                        .cloned()
                        .collect(),
                )
            })
            .collect()
    }

    fn operation(
        method: &str,
        id: &str,
        parameters: &[&str],
        statuses: &[&str],
    ) -> (String, String, Vec<String>, Vec<String>) {
        let owned = |items: &[&str]| items.iter().map(|i| i.to_string()).collect();
        (method.into(), id.into(), owned(parameters), owned(statuses))
    }

    #[test]
    fn a_resource_is_listed_read_put_and_deleted_and_each_names_its_errors() {
        let document = depot();

        assert_eq!(
            operations(&document, "/v2/shipments"),
            [operation(
                "get",
                "listShipments",
                &["query cursor", "query limit"],
                &["200", "400"]
            )]
        );
        assert_eq!(
            operations(&document, "/v2/shipments/{id}"),
            [
                operation(
                    "delete",
                    "deleteShipment",
                    &["path id!", "header If-Match!"],
                    &["204", "404", "409", "412", "428"]
                ),
                operation("get", "readShipment", &["path id!"], &["200", "404"]),
                operation(
                    "put",
                    "putShipment",
                    &["path id!", "header If-Match"],
                    &["200", "201", "400", "404", "409", "412", "422", "428"]
                ),
            ]
        );
    }

    /// Each response's status, media types and the component of each, and
    /// whether it carries an `ETag`.
    fn bodies(operation: &Value) -> BTreeMap<String, (Vec<(String, String)>, bool)> {
        operation["responses"]
            .as_object()
            .expect("responses")
            .iter()
            .map(|(status, response)| {
                let content = response["content"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(media, body)| {
                        let target = body["schema"]["$ref"].as_str().expect("a component");
                        let name = target.rsplit('/').next().expect("a name");
                        (media.clone(), name.to_string())
                    })
                    .collect();
                let etag = response["headers"].get("ETag").is_some();
                (status.clone(), (content, etag))
            })
            .collect()
    }

    fn body(media: &str, component: &str, etag: bool) -> (Vec<(String, String)>, bool) {
        (vec![(media.to_string(), component.to_string())], etag)
    }

    #[test]
    fn a_response_carries_the_record_and_its_etag_or_a_problem() {
        let document = depot();
        let item = &document["paths"]["/v2/shipments/{id}"];
        let record = || body("application/json", "Shipment", true);
        let problem = || body("application/problem+json", "Problem", false);

        assert_eq!(
            bodies(&item["put"]),
            BTreeMap::from([
                ("200".to_string(), record()),
                ("201".to_string(), record()),
                ("400".to_string(), problem()),
                ("404".to_string(), problem()),
                ("409".to_string(), problem()),
                (
                    "412".to_string(),
                    body("application/problem+json", "ShipmentStale", true)
                ),
                ("422".to_string(), problem()),
                ("428".to_string(), problem()),
            ])
        );
        assert_eq!(
            item["put"]["requestBody"],
            json!({
                "required": true,
                "content": { "application/json": {
                    "schema": { "$ref": "#/components/schemas/ShipmentInput" }
                } }
            })
        );
        assert_eq!(bodies(&item["get"])["200"], record());
        assert_eq!(bodies(&item["delete"])["204"], (Vec::new(), false));
        assert_eq!(
            bodies(&document["paths"]["/v2/shipments"]["get"])["200"],
            body("application/json", "ShipmentPage", false)
        );
    }

    #[test]
    fn a_page_holds_records_and_a_cursor_that_the_last_page_leaves_out() {
        let page = component(&depot(), "CarrierPage");
        let carrier = json!({ "id": "depot:c1", "name": "Swift" });

        assert!(page.is_valid(&json!({ "items": [carrier], "next_cursor": "c1" })));
        assert!(page.is_valid(&json!({ "items": [] })));
        assert!(!page.is_valid(&json!({ "next_cursor": "c1" })));
        assert!(!page.is_valid(&json!({ "items": [{ "name": "no id" }] })));
    }

    #[test]
    fn a_stale_update_gets_the_problem_and_the_current_record() {
        let stale = component(&depot(), "CarrierStale");
        let carrier = json!({ "id": "depot:c1", "name": "Swift", "revision": 3 });

        assert!(stale.is_valid(&json!({ "status": 412, "title": "Stale", "current": carrier })));
        assert!(!stale.is_valid(&json!({ "status": 412, "title": "Stale" })));
        assert!(!stale.is_valid(&json!({ "status": "412", "current": carrier })));
    }

    #[test]
    fn a_class_with_no_revision_has_no_etag_and_is_never_stale() {
        let made = "      made: {range: datetime, annotations: {server_assigned: created_at}}\n";
        let document = document(&holding(ITEMS, &format!("{ITEM}{made}")));
        let item = &document["paths"]["/items/{id}"];

        for method in ["get", "put", "delete"] {
            for (status, (content, etag)) in bodies(&item[method]) {
                assert!(!etag, "`{method}` {status} has no `ETag`");
                assert_ne!(status, "412", "`{method}`: {content:?}");
            }
        }
        assert_eq!(document["components"]["schemas"].get("ItemStale"), None);
    }

    #[test]
    fn a_server_assigned_slot_is_read_only_in_the_record_and_absent_from_the_request() {
        let document = depot();
        let schemas = &document["components"]["schemas"];
        let read_only = |component: &str| -> Vec<&String> {
            schemas[component]["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("`{component}` has properties"))
                .iter()
                .filter(|(_, property)| property["readOnly"] == json!(true))
                .map(|(slot, _)| slot)
                .collect()
        };

        for class in ["Shipment", "Parcel"] {
            assert_eq!(
                read_only(class),
                ["created_at", "revision", "updated_at"],
                "`{class}`"
            );
            let input = schemas[&format!("{class}Input")]["properties"]
                .as_object()
                .expect("a request component");
            for slot in ["created_at", "revision", "updated_at"] {
                assert!(!input.contains_key(slot), "`{class}Input` has no `{slot}`");
            }
        }

        let request = component(&document, "ShipmentInput");
        let shipment = json!({
            "id": "depot:s1",
            "name": "First",
            "carried_by": "depot:c1",
            "state": "open",
            "parcels": [{ "id": "depot:p1", "product": "depot:x" }],
            "notes": [{ "text": "fragile" }]
        });
        assert!(request.is_valid(&shipment));
        let mut revised = shipment.clone();
        revised["revision"] = json!(2);
        assert!(!request.is_valid(&revised), "a request sets no revision");
        let mut revised_part = shipment.clone();
        revised_part["parcels"][0]["revision"] = json!(2);
        assert!(
            !request.is_valid(&revised_part),
            "nor one of a part it holds"
        );
    }

    #[test]
    fn a_part_the_server_assigns_nothing_to_keeps_its_component_in_a_request() {
        let document = depot();
        let schemas = document["components"]["schemas"]
            .as_object()
            .expect("components");

        assert!(!schemas.contains_key("NoteInput"));
        assert!(
            !schemas.contains_key("DepotInput"),
            "a root is no resource, so no request carries it"
        );
        let mut found = BTreeSet::new();
        refs(&schemas["ShipmentInput"], &mut found);
        assert_eq!(
            found,
            BTreeSet::from(
                ["Note", "ParcelInput", "StateEnum"]
                    .map(|name| format!("#/components/schemas/{name}"))
            )
        );
    }

    /// An update leaves identified parts out, so no request can require them,
    /// nor the slots the server assigns; everything else a record requires, a
    /// request does.
    #[test]
    fn a_request_requires_what_the_record_does_but_its_identified_parts_and_assigned_slots() {
        let text = holding(
            ITEMS,
            "  Item:\n    attributes:\n      id: {identifier: true}\n      \
             label: {required: true}\n      \
             rev: {range: integer, required: true, annotations: {server_assigned: revision}}\n      \
             parts: {range: Part, multivalued: true, inlined: true, required: true}\n      \
             main: {range: Part, inlined: true, required: true}\n      \
             sizes: {range: Size, multivalued: true, inlined_as_list: true, required: true}\n      \
             made_by: {range: Part, required: true}\n  \
             Part:\n    attributes:\n      id: {identifier: true}\n      \
             rev: {range: integer, annotations: {server_assigned: revision}}\n  \
             Size:\n    attributes:\n      width: {}\n",
        );
        let document = document(&text);
        let schemas = &document["components"]["schemas"];

        assert_eq!(
            schemas["ItemInput"]["required"],
            json!(["id", "label", "made_by", "sizes"])
        );
        assert_eq!(
            schemas["Item"]["required"],
            json!(["id", "label", "made_by", "main", "parts", "rev", "sizes"])
        );
        let request = component(&document, "ItemInput");
        let base = json!({ "id": "i", "label": "l", "made_by": "p", "sizes": [] });
        let with = |slot: &str, value: Value| {
            let mut data = base.clone();
            data[slot] = value;
            request.is_valid(&data)
        };
        assert!(with("parts", Value::Null) && with("main", Value::Null));
        assert!(with("parts", json!({ "p1": {} })), "keyed by the part's id");
        assert!(
            !with("parts", json!({ "p1": { "rev": 1 } })),
            "a part held by key has no assigned slot either"
        );
    }

    #[test]
    fn what_the_document_could_not_say_is_refused_naming_it() {
        let two_roots = holding(ITEMS, ITEM)
            + "  S:\n    tree_root: true\n    attributes:\n      \
               items: {range: Item, multivalued: true, inlined_as_list: true}\n";
        let none = OperationsConfig::default;
        for (text, config, names) in [
            (
                DEPOT.to_string(),
                toml::from_str("[roots.Shipment]\nprefix = \"/v2\"\n").expect("operations"),
                vec!["`Shipment`", "tree_root"],
            ),
            (
                holding(ITEMS, &format!("{ITEM}  ItemInput: {{}}\n")),
                none(),
                vec!["`ItemInput`"],
            ),
            (
                holding(ITEMS, &format!("{ITEM}  ItemPage: {{}}\n")),
                none(),
                vec!["`ItemPage`"],
            ),
            (
                holding(ITEMS, &format!("{ITEM}  Problem: {{}}\n")),
                none(),
                vec!["`Problem`"],
            ),
            (
                holding(ITEMS, &format!("{ITEM}  item input: {{}}\n")),
                none(),
                vec!["class `item input`", "`ItemInput`"],
            ),
            (
                DEPOT.replace("StateEnum", "Problem"),
                v2(),
                vec!["enum `Problem`"],
            ),
            // Only the key-held variant of each is in the way: `part input`
            // is held by key, and so is the `Part` a request holds.
            (
                holding(
                    ITEMS,
                    &format!(
                        "{ITEM}      box: {{range: Box, inlined: true}}\n  \
                         Box:\n    attributes:\n      \
                         parts: {{range: Part, multivalued: true, inlined: true}}\n      \
                         others: {{range: part input, multivalued: true, inlined: true}}\n  \
                         Part:\n    attributes:\n      id: {{identifier: true}}\n      \
                         rev: {{range: integer, annotations: {{server_assigned: revision}}}}\n  \
                         part input:\n    attributes:\n      id: {{identifier: true}}\n"
                    ),
                ),
                none(),
                vec!["`part input`", "`PartInput__identifier_optional`"],
            ),
            (
                two_roots,
                none(),
                vec!["`R.items`", "`S.items`", "`/items`"],
            ),
            (
                holding(&ITEMS.replace("items", "my items"), ITEM),
                none(),
                vec!["`my items`"],
            ),
            (
                holding(ITEMS, &ITEM.replace("id:", "my/id:")),
                none(),
                vec!["`my/id`"],
            ),
        ] {
            let error = try_document(&text, config).expect_err(&format!("refused: {names:?}"));
            for name in names {
                assert!(error.contains(name), "`{error}` names {name}");
            }
        }
    }

    #[test]
    fn a_part_held_by_key_cannot_state_its_assigned_slot_as_a_bare_value() {
        let text = holding(
            ITEMS,
            &format!(
                "{ITEM}      parts: {{range: Part, multivalued: true, inlined: true}}\n      \
                 sizes: {{range: Size, multivalued: true, inlined: true}}\n  \
                 Part:\n    attributes:\n      id: {{identifier: true}}\n      \
                 rev: {{range: integer, annotations: {{server_assigned: revision}}}}\n  \
                 Size:\n    attributes:\n      id: {{identifier: true}}\n      \
                 width: {{range: integer}}\n"
            ),
        );
        let document = document(&text);
        let (record, request) = (
            component(&document, "Item"),
            component(&document, "ItemInput"),
        );
        let bare = json!({ "id": "i", "parts": { "p1": 7 } });

        assert!(record.is_valid(&bare), "a record's part may be compact");
        assert!(!request.is_valid(&bare), "a request sets no revision");
        for parts in [json!({ "p1": {} }), json!({ "p1": null })] {
            assert!(request.is_valid(&json!({ "id": "i", "parts": parts })));
        }
        assert!(
            request.is_valid(&json!({ "id": "i", "sizes": { "s1": 7 } })),
            "a slot the client sets may be compact"
        );
    }

    #[test]
    fn a_request_sets_no_assigned_slot_of_a_part_within_a_part() {
        let text = holding(
            ITEMS,
            &format!(
                "{ITEM}      box: {{range: Box, inlined: true}}\n  \
                 Box:\n    attributes:\n      \
                 parts: {{range: Part, multivalued: true, inlined_as_list: true}}\n  \
                 Part:\n    attributes:\n      label: {{}}\n      \
                 rev: {{range: integer, annotations: {{server_assigned: revision}}}}\n"
            ),
        );
        let request = component(&document(&text), "ItemInput");
        let boxed = |part: Value| json!({ "id": "i", "box": { "parts": [part] } });

        assert!(request.is_valid(&boxed(json!({ "label": "l" }))));
        assert!(!request.is_valid(&boxed(json!({ "label": "l", "rev": 1 }))));
    }

    #[test]
    fn a_required_union_is_optional_in_a_request_where_it_holds_identified_parts() {
        let text = holding(
            ITEMS,
            &format!(
                "{ITEM}      held: {{any_of: [{{range: Size}}, {{range: Part}}], multivalued: true, \
                 inlined_as_list: true, required: true}}\n      \
                 cited: {{any_of: [{{range: Part}}, {{range: string}}], required: true}}\n      \
                 sizes: {{any_of: [{{range: Size}}, {{range: string}}], required: true}}\n{}  \
                 Size:\n    attributes:\n      width: {{}}\n",
                ITEM.replace("Item", "Part")
            ),
        );

        assert_eq!(
            document(&text)["components"]["schemas"]["ItemInput"]["required"],
            json!(["cited", "id", "sizes"])
        );
    }

    #[test]
    fn an_identifier_that_names_another_record_is_that_records_identifier_in_the_url() {
        let text = holding(
            ITEMS,
            "  Item:\n    attributes:\n      user: {identifier: true, range: User}\n  \
             User:\n    attributes:\n      id: {identifier: true, range: integer}\n",
        );

        assert_eq!(
            document(&text)["paths"]["/items/{user}"]["parameters"][0]["schema"],
            json!({ "type": "integer" })
        );
        assert_eq!(
            depot()["paths"]["/v2/shipments/{id}"]["parameters"][0]["schema"],
            json!({ "type": "string" })
        );
    }

    #[test]
    fn two_operations_that_would_share_an_id_are_refused_naming_both() {
        let other = ITEM.replace("Item", "Other");
        let other_items = ITEMS.replace("Item,", "Other,");
        let root_s = "  S:\n    tree_root: true\n    attributes:\n      \
                      things: {range: Item, multivalued: true, inlined_as_list: true}\n";
        for (text, id, holders) in [
            (
                holding(
                    &format!(
                        "{}{}",
                        ITEMS.replace("items", "line_items"),
                        other_items.replace("items", "lineItems")
                    ),
                    &format!("{ITEM}{other}"),
                ),
                "`listLineItems`",
                ["`R.lineItems`", "`R.line_items`"],
            ),
            (
                holding(
                    &format!(
                        "{ITEMS}      more: {{range: RItem, multivalued: true, inlined_as_list: true}}\n"
                    ),
                    &format!("{ITEM}{}{root_s}", ITEM.replace("Item", "RItem")),
                ),
                "`deleteRItem`",
                ["`R.items`", "`R.more`"],
            ),
        ] {
            let error = try_document(&text, OperationsConfig::default())
                .expect_err(&format!("{id} is refused"));
            for name in [id].iter().chain(&holders) {
                assert!(error.contains(name), "`{error}` names {name}");
            }
        }
    }

    #[test]
    fn an_annotated_slot_no_class_has_does_not_stop_the_document() {
        let slots = |value: &str| {
            format!(
                "{}slots:\n  rev: {{range: integer, annotations: {{server_assigned: {value}}}}}\n",
                holding(ITEMS, ITEM)
            )
        };

        for value in ["revision", "version"] {
            let document = try_document(&slots(value), OperationsConfig::default());
            assert!(document.is_ok(), "`{value}`: {document:?}");
        }
        let used = slots("version").replace("  Item:\n", "  Item:\n    slots: [rev]\n");
        let error = try_document(&used, OperationsConfig::default()).expect_err("refused");
        assert!(error.contains("`rev`"), "{error}");
    }

    /// A class with a clashing name that no request, page or problem uses
    /// takes nothing from the document.
    #[test]
    fn a_class_named_for_a_component_the_document_does_not_add_is_kept() {
        let document = document(&holding(ITEMS, &format!("{ITEM}  ItemStale: {{}}\n")));

        assert_eq!(
            document["components"]["schemas"]["ItemStale"]["type"],
            "object"
        );
    }

    #[test]
    fn a_class_two_roots_hold_gets_an_operation_id_under_each() {
        let text = holding(ITEMS, ITEM)
            + "  S:\n    tree_root: true\n    attributes:\n      \
               things: {range: Item, multivalued: true, inlined_as_list: true}\n";
        let document = document(&text);

        let ids = |path: &str| -> Vec<String> {
            operations(&document, path)
                .into_iter()
                .map(|(_, id, _, _)| id)
                .collect()
        };
        assert_eq!(ids("/items"), ["listRItems"]);
        assert_eq!(ids("/things"), ["listSThings"]);
        assert_eq!(
            ids("/things/{id}"),
            ["deleteSItem", "readSItem", "putSItem"]
        );
    }

    #[test]
    fn two_roots_collections_of_one_name_get_a_listing_id_under_each() {
        let text = holding(ITEMS, &format!("{ITEM}{}", ITEM.replace("Item", "Other")))
            + "  S:\n    tree_root: true\n    attributes:\n      \
               items: {range: Other, multivalued: true, inlined_as_list: true}\n";
        let apart = toml::from_str("[roots.S]\nprefix = \"/s\"\n").expect("operations");
        let document = try_document(&text, apart).expect("a document");

        for (path, id) in [("/items", "listRItems"), ("/s/items", "listSItems")] {
            assert_eq!(document["paths"][path]["get"]["operationId"], id, "{path}");
        }
    }

    #[test]
    fn a_collection_that_gets_no_paths_is_named_with_the_reason() {
        for (root_slots, classes, class, reason) in [
            (
                "      items: {range: Item, multivalued: true}\n",
                "  Item:\n    attributes:\n      code: {key: true}\n",
                "Item",
                "identifier",
            ),
            (
                ITEMS,
                "  Item:\n    attributes:\n      a: {}\n",
                "Item",
                "identifier",
            ),
            (
                "      item: {range: Item, inlined: true}\n",
                ITEM,
                "Item",
                "one record",
            ),
            (
                &format!("{ITEMS}{}", ITEMS.replace("items", "others")),
                ITEM,
                "Item",
                "`others`",
            ),
            (
                ITEMS,
                "  Item:\n    abstract: true\n    attributes:\n      id: {identifier: true}\n",
                "Item",
                "abstract",
            ),
            (
                ITEMS,
                &format!("{ITEM}      inner: {{range: Item, multivalued: true, inlined: true}}\n"),
                "Item",
                "itself",
            ),
            (
                "      items: {any_of: [{range: Item}, {range: Other}], multivalued: true, inlined_as_list: true}\n",
                &format!("{ITEM}{}", ITEM.replace("Item", "Other")),
                "items",
                "any_of",
            ),
        ] {
            let text = holding(root_slots, classes);
            let notes = classes_without_operations(&schema(&text), &OperationsConfig::default());

            let [note] = notes.as_slice() else {
                panic!("one note for {text}, not {notes:?}");
            };
            assert!(
                note.contains(&format!("`{class}`")),
                "`{note}` names `{class}`"
            );
            assert!(note.contains(reason), "`{note}` says why: {reason}");
            assert_eq!(document(&text)["paths"], json!({}), "{text}");
        }
    }

    #[test]
    fn a_reference_a_scalar_and_a_resource_are_no_collection_left_out() {
        let text = holding(
            &format!("{ITEMS}      name: {{}}\n      best: {{range: Item}}\n"),
            ITEM,
        );

        assert_eq!(
            classes_without_operations(&schema(&text), &OperationsConfig::default()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_operation_id_is_an_identifier_whatever_the_names_it_is_made_of() {
        let text = holding(
            &ITEMS
                .replace("items", "a.b~c-d")
                .replace("Item,", "named thing,"),
            &ITEM.replace("Item", "named thing"),
        ) + "  other root:\n    tree_root: true\n    attributes:\n      \
               more: {range: named thing, multivalued: true, inlined_as_list: true}\n";
        let document = document(&text);
        let ids: Vec<String> = ["/a.b~c-d", "/a.b~c-d/{id}", "/more"]
            .into_iter()
            .flat_map(|path| operations(&document, path))
            .map(|(_, id, _, _)| id)
            .collect();

        assert_eq!(
            ids,
            [
                "listRABCD",
                "deleteRNamedThing",
                "readRNamedThing",
                "putRNamedThing",
                "listOtherRootMore"
            ]
        );
    }

    #[test]
    fn classes_whose_names_differ_only_in_punctuation_cannot_share_an_operation_id() {
        let text = holding(
            &format!(
                "{}{}",
                ITEMS.replace("Item,", "named thing,"),
                ITEMS
                    .replace("items", "more")
                    .replace("Item,", "named-thing,")
            ),
            &format!(
                "{}{}",
                ITEM.replace("Item", "named thing"),
                ITEM.replace("Item", "named-thing")
            ),
        );

        let error = try_document(&text, OperationsConfig::default()).expect_err("refused");
        for name in ["`deleteNamedThing`", "`R.items`", "`R.more`"] {
            assert!(error.contains(name), "`{error}` names {name}");
        }
    }

    #[test]
    fn a_prefix_no_url_could_begin_with_is_refused_however_the_config_was_built() {
        for prefix in ["v2", "/v2/", "/my api"] {
            let root = RootOperations {
                prefix: prefix.to_string(),
                ..Default::default()
            };
            let config = OperationsConfig {
                roots: BTreeMap::from([("Depot".to_string(), root)]),
                ..Default::default()
            };

            let error = try_document(DEPOT, config).expect_err(prefix);
            for name in [format!("`{prefix}`"), "`Depot`".to_string()] {
                assert!(error.contains(&name), "`{error}` names {name}");
            }
        }
    }

    /// The paths of `document`, sorted.
    fn urls(document: &Value) -> Vec<&str> {
        let paths = document["paths"].as_object().expect("paths");
        paths.keys().map(String::as_str).collect()
    }

    /// A root holding `a` records, which hold `b` records, which hold `c`.
    fn three_deep() -> String {
        holding(
            &list_of("as", "A"),
            &[
                "  A:\n    attributes:\n      code: {identifier: true, range: integer}\n",
                &list_of("bs", "B"),
                &identified("B", &list_of("cs", "C")),
                &identified("C", ""),
            ]
            .concat(),
        )
    }

    #[test]
    fn a_part_is_served_beneath_its_holder_and_takes_both_identifiers() {
        let document = depot();

        assert_eq!(
            operations(&document, "/v2/shipments/{shipment_id}/parcels"),
            [operation(
                "get",
                "listParcels",
                &["path shipment_id!", "query cursor", "query limit"],
                &["200", "400", "404"]
            )]
        );
        let item: Vec<_> = operations(&document, "/v2/shipments/{shipment_id}/parcels/{id}")
            .into_iter()
            .map(|(method, id, parameters, _)| (method, id, parameters[..2].join(" ")))
            .collect();
        assert_eq!(
            item,
            [
                ("delete", "deleteParcel"),
                ("get", "readParcel"),
                ("put", "putParcel")
            ]
            .map(|(method, id)| (
                method.into(),
                id.into(),
                "path shipment_id! path id!".into()
            ))
        );
    }

    #[test]
    fn a_part_of_a_part_takes_the_identifier_of_each_holder_as_that_holder_writes_it() {
        let document = document(&three_deep());

        assert_eq!(
            urls(&document),
            [
                "/as",
                "/as/{a_code}/bs",
                "/as/{a_code}/bs/{b_id}/cs",
                "/as/{a_code}/bs/{b_id}/cs/{id}",
                "/as/{a_code}/bs/{id}",
                "/as/{code}",
            ]
        );
        let parameters = &document["paths"]["/as/{a_code}/bs/{b_id}/cs/{id}"]["parameters"];
        let types: Vec<_> = (0..3)
            .map(|i| (&parameters[i]["name"], &parameters[i]["schema"]["type"]))
            .collect();
        assert_eq!(
            types,
            [
                (&json!("a_code"), &json!("integer")),
                (&json!("b_id"), &json!("string")),
                (&json!("id"), &json!("string")),
            ]
        );
    }

    /// OpenAPI's own schema does not compare a URL with its parameters.
    #[test]
    fn every_url_declares_exactly_the_parameters_it_names() {
        let with_root = config("[roots.Depot]\noperations = [\"read\", \"update\"]\n");
        for document in [
            depot(),
            document(&three_deep()),
            try_document(DEPOT, with_root).expect("a document"),
        ] {
            assert_eq!(conforms_to_openapi_3_1(&document), Ok(()));
            for (url, item) in document["paths"].as_object().expect("paths") {
                let named: Vec<&str> = url
                    .split('/')
                    .filter_map(|segment| segment.strip_prefix('{')?.strip_suffix('}'))
                    .collect();
                let declared: Vec<&str> = item["parameters"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|parameter| parameter["name"].as_str().expect("a name"))
                    .collect();
                assert_eq!(declared, named, "`{url}`");
            }
        }
    }

    #[test]
    fn a_part_with_no_identifier_has_no_url_and_is_in_its_holders_component() {
        let document = depot();

        let naming_notes: Vec<_> = urls(&document)
            .into_iter()
            .filter(|url| url.contains("note"))
            .collect();
        assert_eq!(naming_notes, Vec::<&str>::new());
        for holder in ["Shipment", "ShipmentInput"] {
            let mut found = BTreeSet::new();
            refs(&document["components"]["schemas"][holder], &mut found);
            assert!(
                found.contains("#/components/schemas/Note"),
                "`{holder}` holds {found:?}"
            );
        }
        assert_eq!(
            classes_without_operations(&schema(DEPOT), &OperationsConfig::default()),
            Vec::<String>::new(),
            "a note is served with its shipment, so nothing is left out"
        );
    }

    #[test]
    fn a_class_that_holds_itself_within_a_resource_gets_no_paths_and_is_named_once() {
        for (classes, endless) in [
            (
                identified("Folder", &list_of("folders", "Folder")),
                vec!["Folder"],
            ),
            (
                identified("Folder", &list_of("inner", "Inner"))
                    + &identified("Inner", &list_of("folders", "Folder")),
                vec!["Folder", "Inner"],
            ),
        ] {
            let text = holding(
                ITEMS,
                &format!("{ITEM}{}{classes}", list_of("folders", "Folder")),
            );

            assert_eq!(urls(&document(&text)), ["/items", "/items/{id}"], "{text}");
            let notes = classes_without_operations(&schema(&text), &OperationsConfig::default());
            assert_eq!(notes.len(), endless.len(), "{notes:?}");
            for (note, class) in notes.iter().zip(endless) {
                assert!(
                    note.contains(&format!("`{class}`")) && note.contains("itself"),
                    "`{note}` names `{class}` and says why"
                );
            }
        }
    }

    #[test]
    fn a_part_no_url_can_reach_is_named_with_its_slot_its_holder_and_the_reason() {
        let text = holding(
            ITEMS,
            &[
                ITEM,
                "      box: {range: Box}\n      made_by: {range: Cited}\n      \
                 either: {any_of: [{range: Choice}, {range: string}], inlined: true}\n      \
                 label: {range: Label, inlined: true}\n      \
                 cites: {any_of: [{range: Cited}, {range: string}]}\n      \
                 sizes: {any_of: [{range: Size}, {range: string}], inlined: true}\n",
                &list_of("ideas", "Idea"),
                &list_of("first", "Twice"),
                &list_of("second", "Twice"),
                "  Box:\n    attributes:\n",
                &list_of("parts", "Part"),
                &identified("Part", ""),
                &identified("Cited", ""),
                "  Size:\n    attributes:\n      width: {}\n",
                &identified("Choice", &list_of("options", "Option")),
                &identified("Option", ""),
                &identified("Label", &list_of("marks", "Mark")),
                &identified("Mark", ""),
                &identified("Twice", &list_of("halves", "Half")),
                &identified("Half", ""),
                &identified("Idea", "")
                    .replace("    attributes", "    abstract: true\n    attributes"),
            ]
            .concat(),
        );
        let notes = classes_without_operations(&schema(&text), &OperationsConfig::default());

        let expected = [
            ("parts", "Box", "no URL of its own"),
            ("either", "Item", "any_of"),
            ("label", "Item", "one record"),
            ("marks", "Label", "no URL of its own"),
            ("options", "Choice", "no URL of its own"),
            ("halves", "Twice", "no URL of its own"),
            ("ideas", "Item", "abstract"),
            ("second", "Item", "more than one collection"),
        ];
        for (slot, holder, reason) in expected {
            let named = [slot, holder].map(|name| format!("`{name}`"));
            let about: Vec<_> = notes
                .iter()
                .filter(|note| named.iter().all(|name| note.contains(name)))
                .collect();
            let [note] = about.as_slice() else {
                panic!("one note names {named:?}: {notes:#?}");
            };
            assert!(note.contains(reason), "`{note}` says why: {reason}");
        }
        assert_eq!(notes.len(), expected.len(), "{notes:#?}");
        assert_eq!(urls(&document(&text)), ["/items", "/items/{id}"]);
    }

    #[test]
    fn a_part_left_out_beneath_two_roots_is_named_once() {
        let text = holding(
            ITEMS,
            &format!(
                "{ITEM}      box: {{range: Box, inlined: true}}\n{}",
                identified("Box", "")
            ),
        ) + "  S:\n    tree_root: true\n    attributes:\n"
            + &list_of("things", "Item");

        let notes = classes_without_operations(&schema(&text), &OperationsConfig::default());

        assert_eq!(notes.len(), 1, "{notes:?}");
    }

    #[test]
    fn a_class_with_no_revision_takes_only_a_star_as_its_if_match() {
        let plain = document(&holding(ITEMS, ITEM));
        let depot = depot();
        let if_match = |item: &Value, method: &str| {
            let parameter = item[method]["parameters"][0].clone();
            assert_eq!(parameter["name"], "If-Match");
            (
                parameter["required"] == json!(true),
                parameter["schema"].clone(),
            )
        };
        let star = json!({ "type": "string", "const": "*" });
        let any = json!({ "type": "string" });

        let item = &plain["paths"]["/items/{id}"];
        assert_eq!(
            if_match(item, "put"),
            (false, star.clone()),
            "a create has none"
        );
        assert_eq!(if_match(item, "delete"), (true, star));
        let revisioned = &depot["paths"]["/v2/shipments/{id}"];
        assert_eq!(if_match(revisioned, "put"), (false, any.clone()));
        assert_eq!(if_match(revisioned, "delete"), (true, any));
    }

    /// The methods at each of the carrier's URLs, and the components beside
    /// `Carrier` that only its operations use.
    #[test]
    fn a_resource_has_only_the_operations_its_entry_lists() {
        for (listed, collection, item, components) in [
            (
                r#""read", "list""#,
                vec!["get"],
                vec!["get"],
                vec!["CarrierPage"],
            ),
            (r#""list""#, vec!["get"], vec![], vec!["CarrierPage"]),
            (r#""delete""#, vec![], vec!["delete"], vec!["CarrierStale"]),
            (r#""create""#, vec![], vec!["put"], vec!["CarrierInput"]),
            (
                r#""update""#,
                vec![],
                vec!["put"],
                vec!["CarrierInput", "CarrierStale"],
            ),
            ("", vec![], vec![], vec![]),
        ] {
            let offered = config(&format!("[resources.Carrier]\noperations = [{listed}]\n"));
            let document = try_document(DEPOT, offered).expect("a document");
            let methods = |url: &str| -> Vec<String> {
                match document["paths"].get(url) {
                    Some(_) => operations(&document, url)
                        .into_iter()
                        .map(|o| o.0)
                        .collect(),
                    None => Vec::new(),
                }
            };

            assert_eq!(methods("/carriers"), collection, "[{listed}]");
            assert_eq!(methods("/carriers/{id}"), item, "[{listed}]");
            let added: Vec<_> = document["components"]["schemas"]
                .as_object()
                .expect("components")
                .keys()
                .filter_map(|name| name.strip_prefix("Carrier").map(|_| name.as_str()))
                .filter(|name| *name != "Carrier")
                .collect();
            assert_eq!(added, components, "[{listed}]");
            assert_eq!(methods("/shipments/{id}"), ["delete", "get", "put"]);
            assert_eq!(conforms_to_openapi_3_1(&document), Ok(()));
        }
    }

    #[test]
    fn a_service_with_no_operations_at_all_adds_nothing_to_the_document() {
        let none = config("[resources.Item]\noperations = []\n");
        let document = try_document(&holding(ITEMS, ITEM), none).expect("a document");

        let components = document["components"]["schemas"]
            .as_object()
            .expect("components");
        assert_eq!(components.keys().collect::<Vec<_>>(), ["Item", "R"]);
        assert_eq!(document["paths"], json!({}));
    }

    /// One `PUT` creates and updates, so what it takes and answers follows
    /// from which of the two is offered.
    #[test]
    fn a_put_that_only_creates_or_only_updates_says_so() {
        for (listed, if_match, statuses) in [
            ("create", None, vec!["200", "201", "400", "409", "422"]),
            (
                "update",
                Some("header If-Match!"),
                vec!["200", "400", "404", "409", "412", "422", "428"],
            ),
        ] {
            let offered = config(&format!(
                "[resources.Shipment]\noperations = [\"{listed}\"]\n\
                 [resources.Parcel]\noperations = [\"{listed}\"]\n"
            ));
            let document = try_document(DEPOT, offered).expect("a document");

            let parameters: Vec<&str> = std::iter::once("path id!").chain(if_match).collect();
            assert_eq!(
                operations(&document, "/shipments/{id}"),
                [operation("put", "putShipment", &parameters, &statuses)]
            );
            let parcel = &operations(&document, "/shipments/{shipment_id}/parcels/{id}")[0];
            assert!(
                parcel.3.contains(&"404".to_string()),
                "its shipment may not exist: {parcel:?}"
            );
        }
    }

    #[test]
    fn a_put_has_a_description_only_where_there_is_something_to_describe() {
        let create = "operations = [\"create\"]\n";
        let offered = config(&format!(
            "[roots.Depot]\n{create}[resources.Carrier]\n{create}"
        ));
        let document = try_document(DEPOT, offered).expect("a document");

        let described = |url: &str| document["paths"][url]["put"].get("description").is_some();
        assert!(!described("/depot"), "a root has no identifier in its URL");
        assert!(described("/carriers/{id}"));
    }

    #[test]
    fn a_resource_with_no_operations_keeps_the_paths_of_its_parts() {
        let none = config("[resources.Shipment]\noperations = []\n");
        let document = try_document(DEPOT, none).expect("a document");

        let shipments: Vec<_> = urls(&document)
            .into_iter()
            .filter(|url| url.starts_with("/shipments"))
            .collect();
        assert_eq!(
            shipments,
            [
                "/shipments/{shipment_id}/parcels",
                "/shipments/{shipment_id}/parcels/{id}"
            ]
        );
    }

    #[test]
    fn a_name_no_url_can_have_is_refused_only_where_a_url_would_have_it() {
        let parts = list_of("my parts", "Part");
        let text = holding(ITEMS, &format!("{ITEM}{parts}{}", identified("Part", "")));
        let held = holding(
            ITEMS,
            &(identified("Item", "").replace("id:", "my/id:")
                + &list_of("parts", "Part")
                + &identified("Part", "")),
        );
        let off = |class: &str| format!("[resources.{class}]\noperations = []\n");

        let error = try_document(&text, config("")).expect_err("refused");
        assert!(error.contains("`my parts`"), "{error}");
        assert!(try_document(&text, config(&off("Part"))).is_ok());

        let error = try_document(&held, config(&off("Item"))).expect_err("its parts' URLs have it");
        assert!(error.contains("`my/id`"), "{error}");
        let both = off("Item") + &off("Part");
        assert!(try_document(&held, config(&both)).is_ok());
    }

    #[test]
    fn a_root_has_a_url_only_when_it_is_given_operations() {
        assert!(!urls(&depot()).contains(&"/v2/depot"));

        let all = r#"["read", "create", "update", "delete"]"#;
        let served = config(&format!(
            "[roots.Depot]\nprefix = \"/v2\"\noperations = {all}\n"
        ));
        let document = try_document(DEPOT, served).expect("a document");

        assert_eq!(
            operations(&document, "/v2/depot"),
            [
                operation(
                    "delete",
                    "deleteDepot",
                    &["header If-Match!"],
                    &["204", "404", "409", "412", "428"]
                ),
                operation("get", "readDepot", &[], &["200", "404"]),
                operation(
                    "put",
                    "putDepot",
                    &["header If-Match"],
                    &["200", "201", "400", "404", "409", "412", "422", "428"]
                ),
            ]
        );
        let schemas = document["components"]["schemas"]
            .as_object()
            .expect("components");
        assert!(schemas.contains_key("DepotInput") && !schemas.contains_key("DepotPage"));
        assert_eq!(
            operations(&document, "/v2/shipments")[0].1,
            "listShipments",
            "what the root holds keeps its paths"
        );
    }

    #[test]
    fn a_root_with_no_identifier_can_be_served_under_a_url_made_of_its_words() {
        let text = holding("      motto: {}\n", "").replace("  R:\n", "  HomePage:\n");
        let served = config("[roots.HomePage]\noperations = [\"read\"]\n");

        assert_eq!(
            classes_without_operations(&schema(&text), &served),
            Vec::<String>::new()
        );
        let document = try_document(&text, served).expect("a document");
        assert_eq!(
            operations(&document, "/home_page"),
            [operation("get", "readHomePage", &[], &["200", "404"])]
        );
    }

    #[test]
    fn an_entry_for_what_is_no_resource_is_refused_naming_the_class() {
        for class in ["Note", "Warehouse", "Depot"] {
            let entry = config(&format!("[resources.{class}]\noperations = [\"read\"]\n"));
            let error = try_document(DEPOT, entry).expect_err(class);
            assert!(error.contains(&format!("`{class}`")), "`{error}`");
            assert_eq!(
                error.contains("operations.roots.Depot"),
                class == "Depot",
                "a root is told where its operations go: `{error}`"
            );
        }
        let listed = config("[roots.Depot]\noperations = [\"list\"]\n");
        let error = try_document(DEPOT, listed).expect_err("refused");
        assert!(
            error.contains("`Depot`") && error.contains("list"),
            "{error}"
        );
    }

    #[test]
    fn a_shared_url_is_refused_naming_both_until_a_prefix_parts_them() {
        let two_roots = holding(ITEMS, &identified("Item", &list_of("parts", "Part")))
            + &identified("Part", "")
            + "  S:\n    tree_root: true\n    attributes:\n"
            + &list_of("items", "Thing")
            + &identified("Thing", &list_of("parts", "Part"));
        let parts_in_one = holding(ITEMS, &identified("Item", &list_of("parts", "Part")))
            + &identified("Part", "")
            + "  S:\n    tree_root: true\n    attributes:\n"
            + &list_of("items", "Thing")
            + &identified("Thing", "");
        let root_and_slot = holding(&ITEMS.replace("items", "r"), ITEM);
        let reading_r = "[roots.R]\noperations = [\"read\"]\n";
        for (text, clashing, parted, names) in [
            (
                &two_roots,
                "",
                "[roots.S]\nprefix = \"/s\"\n",
                ["`R.items`", "`S.items`", "`/items`"],
            ),
            // The holders offer nothing, and their parts still meet.
            (
                &two_roots,
                "[resources.Item]\noperations = []\n[resources.Thing]\noperations = []\n",
                "[roots.S]\nprefix = \"/s\"\n",
                ["`R.items`", "`S.items`", "`/items`"],
            ),
            // `/items` would list one class and `/items/{id}` read the other.
            (
                &two_roots,
                "[resources.Item]\noperations = [\"read\"]\n\
                 [resources.Thing]\noperations = [\"list\"]\n\
                 [resources.Part]\noperations = []\n",
                "[roots.S]\nprefix = \"/s\"\n",
                ["`R.items`", "`S.items`", "`/items`"],
            ),
            // `/items/{id}` would be a `Thing`, and hold the parts of an `Item`.
            (
                &parts_in_one,
                "[resources.Item]\noperations = []\n",
                "[resources.Item]\noperations = []\n[resources.Part]\noperations = []\n",
                ["`R.items`", "`S.items`", "`/items`"],
            ),
            (&root_and_slot, reading_r, "", ["`R`", "`R.r`", "`/r`"]),
            (
                &root_and_slot,
                "[roots.R]\noperations = [\"read\"]\n[resources.Item]\noperations = [\"read\"]\n",
                "[resources.Item]\noperations = [\"read\"]\n",
                ["`R`", "`R.r`", "`/r`"],
            ),
        ] {
            let error = try_document(text, config(clashing)).expect_err(clashing);
            for name in names {
                assert!(error.contains(name), "`{error}` names {name}");
            }
            assert!(try_document(text, config(parted)).is_ok(), "{parted}");
        }
    }

    #[test]
    fn a_url_that_would_name_one_parameter_twice_is_refused_naming_it() {
        let text = holding(
            ITEMS,
            &format!(
                "{ITEM}{}  Part:\n    attributes:\n      item_id: {{identifier: true}}\n",
                list_of("parts", "Part")
            ),
        );

        let error = try_document(&text, OperationsConfig::default()).expect_err("refused");

        for name in ["`item_id`", "`R.items.parts`"] {
            assert!(error.contains(name), "`{error}` names {name}");
        }
    }

    #[test]
    fn a_class_held_in_several_places_gets_operation_ids_naming_as_few_holders_as_tell_them_apart()
    {
        let text = holding(
            &(list_of("items", "Item") + &list_of("boxes", "Box")),
            &(identified("Item", &list_of("parts", "Part"))
                + &identified("Box", &list_of("parts", "Part"))
                + &identified("Part", "")),
        ) + "  S:\n    tree_root: true\n    attributes:\n"
            + &list_of("kept", "Item");
        let document = document(&text);

        for (url, id) in [
            ("/items/{item_id}/parts", "listRItemParts"),
            ("/kept/{item_id}/parts", "listSItemParts"),
            ("/boxes/{box_id}/parts", "listBoxParts"),
            ("/boxes/{box_id}/parts/{id}", "deleteBoxPart"),
            ("/boxes", "listBoxes"),
            ("/kept", "listSKept"),
        ] {
            assert_eq!(operations(&document, url)[0].1, id, "`{url}`");
        }

        let listed = config("[resources.Part]\noperations = [\"list\"]\n");
        let document = try_document(&text, listed).expect("a document");
        let parts: Vec<_> = urls(&document)
            .into_iter()
            .filter(|url| url.contains("/parts"))
            .collect();
        assert_eq!(
            parts,
            [
                "/boxes/{box_id}/parts",
                "/items/{item_id}/parts",
                "/kept/{item_id}/parts"
            ],
            "an entry holds wherever the class is held"
        );
    }

    #[test]
    fn a_schema_whose_roots_hold_nothing_is_named_as_having_no_paths() {
        let rootless = holding(ITEMS, ITEM).replace("    tree_root: true\n", "");
        for (text, reason) in [
            (rootless, "no class is a `tree_root`"),
            (
                holding("      name: {}\n", ITEM),
                "no `tree_root` class holds",
            ),
        ] {
            let notes = classes_without_operations(&schema(&text), &OperationsConfig::default());

            assert_eq!(document(&text)["paths"], json!({}));
            let [note] = notes.as_slice() else {
                panic!("one note for {text}, not {notes:?}");
            };
            assert!(note.contains(reason), "`{note}` says why: {reason}");
        }
    }

    #[test]
    fn operations_name_their_components_as_the_records_components_are_named() {
        let text = holding(
            &ITEMS.replace("Item,", "stock item,"),
            &ITEM.replace("Item", "stock item").replace(
                "      id: {identifier: true}\n",
                "      id: {identifier: true}\n      rev:\n        range: integer\n        \
                 annotations: {server_assigned: revision}\n",
            ),
        );

        let document = document(&text);

        assert_eq!(conforms_to_openapi_3_1(&document), Ok(()));
        let schemas = document["components"]["schemas"]
            .as_object()
            .expect("components");
        let names: Vec<_> = schemas.keys().collect();
        assert_eq!(
            names,
            [
                "Problem",
                "R",
                "StockItem",
                "StockItemInput",
                "StockItemPage",
                "StockItemStale"
            ]
        );
        let mut found = BTreeSet::new();
        refs(&document, &mut found);
        for target in found {
            let name = target.strip_prefix(COMPONENTS).expect("a component");
            assert!(schemas.contains_key(name), "`{target}` is in the document");
        }
        assert_eq!(
            schemas["StockItem"]["properties"]["rev"]["readOnly"],
            json!(true)
        );
        assert_eq!(
            document["paths"]["/items/{id}"]["parameters"][0]["schema"],
            json!({ "type": "string" })
        );
    }
}
