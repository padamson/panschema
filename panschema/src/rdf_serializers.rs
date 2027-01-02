//! RDF Serializers
//!
//! Provides multiple RDF serialization formats using sophia.
//! Builds an RDF graph from LinkML IR and serializes to JSON-LD, RDF/XML, N-Triples.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use sophia::api::graph::{Graph, MutableGraph};
use sophia::api::ns::{Namespace, rdf, rdfs};
use sophia::api::serializer::{QuadSerializer, TripleSerializer};
use sophia::inmem::graph::FastGraph;
use sophia::iri::Iri;

use crate::instances::instance_iri_string;
use crate::io::{IoError, IoResult, Writer};
use crate::linkml::{SchemaDefinition, SlotDefinition};
use crate::linkml_resolve::{
    class_iri_by_name, class_iri_string, enum_iri_string, enum_value_iri, expand_curie_or_verbatim,
    ontology_iri_string, permissible_value_iri, resolve_reference_iri, slot_iri_by_name,
    slot_iri_string,
};

// Namespace constants
pub(crate) const DCTERMS_NS: &str = "http://purl.org/dc/terms/";
pub(crate) const DCAT_NS: &str = "http://www.w3.org/ns/dcat#";
const SKOS_NS: &str = "http://www.w3.org/2004/02/skos/core#";
pub(crate) const SH_NS: &str = "http://www.w3.org/ns/shacl#";
pub(crate) use crate::primitives::{OWL_NS, RDF_NS, RDFS_NS, XSD_NS};

/// Build a sophia Turtle prefix map from the schema's `prefixes:` block plus
/// the given per-writer builtin prefixes (e.g. `xsd:` for OWL, `sh:` for
/// SHACL) — one builder shared by every Turtle-emitting writer so their
/// declarations can't drift. A builtin whose name the schema already declares
/// is left to the schema's binding. Entries that fail sophia's prefix/IRI
/// validation are dropped with a `tracing::warn!` (they can't appear in the
/// output anyway).
pub(crate) fn build_turtle_prefix_map(
    schema: &SchemaDefinition,
    builtins: &[(&str, &str)],
) -> Vec<sophia::api::prefix::PrefixMapPair> {
    use sophia::api::prefix::Prefix;
    schema
        .prefixes
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_str()))
        .chain(
            builtins
                .iter()
                .copied()
                .filter(|(name, _)| !schema.prefixes.contains_key(*name)),
        )
        .filter_map(|(name, base)| {
            let prefix = Prefix::new(name.to_string().into_boxed_str())
                .map_err(|e| tracing::warn!(prefix = name, error = %e, "skipping invalid prefix"))
                .ok()?;
            let iri = Iri::new(base.to_string().into_boxed_str())
                .map_err(
                    |e| tracing::warn!(prefix = name, base, error = %e, "skipping bad base IRI"),
                )
                .ok()?;
            Some((prefix, iri))
        })
        .collect()
}

/// Emit one SKOS triple per mapping value for the subject IRI,
/// CURIE-expanded against the schema's prefixes.
#[allow(clippy::too_many_arguments)]
fn emit_mappings(
    graph: &mut FastGraph,
    subject_iri: &Iri<String>,
    schema: &SchemaDefinition,
    exact: &[String],
    close: &[String],
    related: &[String],
    narrow: &[String],
    broad: &[String],
) -> IoResult<()> {
    let skos = Namespace::new_unchecked(SKOS_NS);
    for (predicate_name, values) in [
        ("exactMatch", exact),
        ("closeMatch", close),
        ("relatedMatch", related),
        ("narrowMatch", narrow),
        ("broadMatch", broad),
    ] {
        if values.is_empty() {
            continue;
        }
        let predicate = skos
            .get(predicate_name)
            .map_err(|e| IoError::Parse(e.to_string()))?;
        for value in values {
            let object_iri = make_iri(&expand_curie_or_verbatim(schema, value))?;
            triple(graph, subject_iri, predicate, &object_iri)?;
        }
    }
    Ok(())
}

/// Emit the editorial cross-references for a subject IRI: one
/// `skos:altLabel` literal per alias and one `rdfs:seeAlso` IRI per
/// `see_also` reference (CURIE-expanded against the schema's prefixes).
fn emit_aliases_and_see_also(
    graph: &mut FastGraph,
    subject_iri: &Iri<String>,
    schema: &SchemaDefinition,
    aliases: &[String],
    see_also: &[String],
) -> IoResult<()> {
    let skos = Namespace::new_unchecked(SKOS_NS);
    let skos_alt_label = skos
        .get("altLabel")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    for alias in aliases {
        triple(graph, subject_iri, skos_alt_label, alias.as_str())?;
    }
    for reference in see_also {
        let object_iri = make_iri(&expand_curie_or_verbatim(schema, reference))?;
        triple(graph, subject_iri, rdfs::seeAlso, &object_iri)?;
    }
    Ok(())
}

/// Build an RDF graph from a SchemaDefinition
pub fn build_rdf_graph(schema: &SchemaDefinition) -> IoResult<FastGraph> {
    let mut graph = FastGraph::new();

    let owl = Namespace::new_unchecked(OWL_NS);
    let dcterms = Namespace::new_unchecked(DCTERMS_NS);

    // Ontology IRI
    let ontology_iri_str = ontology_iri_string(schema);
    let ontology_iri = make_iri(ontology_iri_str)?;

    // Ontology declaration
    let owl_ontology = owl
        .get("Ontology")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    triple(&mut graph, &ontology_iri, rdf::type_, owl_ontology)?;

    // rdfs:label from title
    if let Some(ref title) = schema.title {
        triple(&mut graph, &ontology_iri, rdfs::label, title.as_str())?;
    }

    // rdfs:comment from description
    if let Some(ref description) = schema.description {
        triple(
            &mut graph,
            &ontology_iri,
            rdfs::comment,
            description.as_str(),
        )?;
    }

    // owl:versionInfo
    let owl_version_info = owl
        .get("versionInfo")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    if let Some(ref version) = schema.version {
        triple(
            &mut graph,
            &ontology_iri,
            owl_version_info,
            version.as_str(),
        )?;

        // owl:versionIRI — one separator whichever way the `id` is spelled
        // (a slash-ended and a bare `id:` are both legal LinkML, and an
        // empty path segment would make it a different resource).
        if let Some(ref id) = schema.id {
            let version_iri = make_iri(&format!("{}/{}", id.trim_end_matches('/'), version))?;
            let owl_version_iri = owl
                .get("versionIRI")
                .map_err(|e| IoError::Parse(e.to_string()))?;
            triple(&mut graph, &ontology_iri, owl_version_iri, &version_iri)?;
        }
    }

    // dcterms:license
    let dcterms_license = dcterms
        .get("license")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    if let Some(ref license) = schema.license {
        let license_iri = make_iri(license)?;
        triple(&mut graph, &ontology_iri, dcterms_license, &license_iri)?;
    }

    // dcterms:creator from contributors
    let dcterms_creator = dcterms
        .get("creator")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    for contributor in &schema.contributors {
        triple(
            &mut graph,
            &ontology_iri,
            dcterms_creator,
            contributor.name.as_str(),
        )?;
    }

    // dcterms:created
    let dcterms_created = dcterms
        .get("created")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    if let Some(ref created) = schema.created {
        triple(&mut graph, &ontology_iri, dcterms_created, created.as_str())?;
    }

    // dcterms:modified
    let dcterms_modified = dcterms
        .get("modified")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    if let Some(ref modified) = schema.modified {
        triple(
            &mut graph,
            &ontology_iri,
            dcterms_modified,
            modified.as_str(),
        )?;
    }

    // Classes
    let owl_class = owl
        .get("Class")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    let owl_deprecated = owl
        .get("deprecated")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    let owl_union_of = owl
        .get("unionOf")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    let rdfs_subclass_of = rdfs::subClassOf;

    for (name, class_def) in &schema.classes {
        let class_iri_str = class_iri_string(name, class_def, schema);
        let class_iri = make_iri(&class_iri_str)?;

        // rdf:type owl:Class
        triple(&mut graph, &class_iri, rdf::type_, owl_class)?;

        // owl:deprecated true — a Rust bool serializes as an
        // `xsd:boolean`-typed literal.
        if class_def.deprecated.is_some() {
            triple(&mut graph, &class_iri, owl_deprecated, true)?;
        }

        // rdfs:label
        let label = class_def.annotations.label_or(name);
        triple(&mut graph, &class_iri, rdfs::label, label.as_str())?;

        // rdfs:comment from description
        if let Some(ref description) = class_def.description {
            triple(&mut graph, &class_iri, rdfs::comment, description.as_str())?;
        }

        // rdfs:subClassOf from is_a and each mixin. LinkML treats mixins
        // as multiple inheritance; in OWL that maps to one rdfs:subClassOf
        // edge per parent, including each mixin.
        for parent in class_def.is_a.iter().chain(class_def.mixins.iter()) {
            let parent_iri_str = class_iri_by_name(parent, schema);
            let parent_iri = make_iri(&parent_iri_str)?;
            triple(&mut graph, &class_iri, rdfs_subclass_of, &parent_iri)?;
        }

        // External rdfs:subClassOf grounding (`subclass_of:` in
        // LinkML) — typically an upstream ontology class (BFO, CCO,
        // IAO, …). Same predicate as `is_a`, but resolves through
        // the schema's prefix table rather than the local classes
        // map. Single-valued per the LinkML metamodel.
        if let Some(external) = class_def.subclass_of.as_deref() {
            let target_iri = make_iri(&expand_curie_or_verbatim(schema, external))?;
            triple(&mut graph, &class_iri, rdfs_subclass_of, &target_iri)?;
        }

        emit_mappings(
            &mut graph,
            &class_iri,
            schema,
            &class_def.exact_mappings,
            &class_def.close_mappings,
            &class_def.related_mappings,
            &class_def.narrow_mappings,
            &class_def.broad_mappings,
        )?;

        emit_aliases_and_see_also(
            &mut graph,
            &class_iri,
            schema,
            &class_def.aliases,
            &class_def.see_also,
        )?;
    }

    // Enums. A permissible value set is a class whose members are the named
    // individuals it enumerates, so a consumer can read the allowed values
    // off the ontology instead of only out of the docs. `owl:oneOf` closes
    // the set; a value's `meaning:` CURIE, when given, is its IRI.
    let owl_named_individual_t = owl
        .get("NamedIndividual")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    let owl_one_of = owl
        .get("oneOf")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    for (enum_name, enum_def) in &schema.enums {
        let enum_iri = make_iri(&enum_iri_string(enum_name, schema))?;
        triple(&mut graph, &enum_iri, rdf::type_, owl_class)?;
        triple(&mut graph, &enum_iri, rdfs::label, enum_name.as_str())?;
        if let Some(description) = &enum_def.description {
            triple(&mut graph, &enum_iri, rdfs::comment, description.as_str())?;
        }
        if enum_def.deprecated.is_some() {
            triple(&mut graph, &enum_iri, owl_deprecated, true)?;
        }

        let mut value_iris = Vec::new();
        for (key, pv) in &enum_def.permissible_values {
            let value_iri_str = permissible_value_iri(enum_name, key, pv, schema);
            let value_iri = make_iri(&value_iri_str)?;
            triple(&mut graph, &value_iri, rdf::type_, owl_named_individual_t)?;
            triple(&mut graph, &value_iri, rdf::type_, &enum_iri)?;
            triple(&mut graph, &value_iri, rdfs::label, pv.text_or(key))?;
            if let Some(description) = &pv.description {
                triple(&mut graph, &value_iri, rdfs::comment, description.as_str())?;
            }
            value_iris.push(value_iri);
        }
        emit_rdf_list(&mut graph, &enum_iri, owl_one_of, value_iris)?;
    }

    // Custom types: each an `rdfs:Datatype` equal to the XSD datatype its
    // values are literals of, restricted by the facets `verify` reads of it.
    let datatypes = owl_datatypes(schema);
    let owl_equivalent_class = owl
        .get("equivalentClass")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    let owl_on_datatype = owl
        .get("onDatatype")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    let owl_with_restrictions = owl
        .get("withRestrictions")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    let xsd_pattern = make_iri(&format!("{XSD_NS}pattern"))?;
    let xsd_min_inclusive = make_iri(&format!("{XSD_NS}minInclusive"))?;
    let xsd_max_inclusive = make_iri(&format!("{XSD_NS}maxInclusive"))?;
    for (
        name,
        OwlDatatype {
            iri: type_iri,
            definition: type_def,
            literal,
            facets,
        },
    ) in &datatypes
    {
        let type_iri = make_iri(type_iri)?;
        triple(&mut graph, &type_iri, rdf::type_, rdfs::Datatype)?;
        triple(&mut graph, &type_iri, rdfs::label, *name)?;
        if let Some(description) = &type_def.description {
            triple(&mut graph, &type_iri, rdfs::comment, description.as_str())?;
        }
        if type_def.deprecated.is_some() {
            triple(&mut graph, &type_iri, owl_deprecated, true)?;
        }
        emit_mappings(
            &mut graph,
            &type_iri,
            schema,
            &type_def.exact_mappings,
            &type_def.close_mappings,
            &type_def.related_mappings,
            &type_def.narrow_mappings,
            &type_def.broad_mappings,
        )?;
        emit_aliases_and_see_also(
            &mut graph,
            &type_iri,
            schema,
            &type_def.aliases,
            &type_def.see_also,
        )?;
        let datatype = make_iri(literal.datatype)?;
        if facets.is_empty() {
            triple(&mut graph, &type_iri, owl_equivalent_class, &datatype)?;
            continue;
        }
        let restricted = fresh_node();
        triple(&mut graph, &type_iri, owl_equivalent_class, &restricted)?;
        triple(&mut graph, &restricted, rdf::type_, rdfs::Datatype)?;
        triple(&mut graph, &restricted, owl_on_datatype, &datatype)?;
        let mut cells = Vec::new();
        if let Some((_, Some(pattern))) = &facets.pattern {
            let cell = fresh_node();
            triple(&mut graph, &cell, &xsd_pattern, pattern.as_str())?;
            cells.push(cell);
        }
        for (facet, bound) in [
            (&xsd_min_inclusive, &facets.minimum),
            (&xsd_max_inclusive, &facets.maximum),
        ] {
            if let Some((lexical, bound_datatype)) = bound {
                let cell = fresh_node();
                triple(
                    &mut graph,
                    &cell,
                    facet,
                    typed_literal(lexical, bound_datatype),
                )?;
                cells.push(cell);
            }
        }
        emit_rdf_list(&mut graph, &restricted, owl_with_restrictions, cells)?;
    }

    // Properties (slots)
    let owl_object_property = owl
        .get("ObjectProperty")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    let owl_datatype_property = owl
        .get("DatatypeProperty")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    let owl_inverse_of = owl
        .get("inverseOf")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    // OWL relationship-characteristic classes, in the same order as the
    // slot's bool flags below.
    let owl_characteristic_types = [
        owl.get("SymmetricProperty"),
        owl.get("AsymmetricProperty"),
        owl.get("ReflexiveProperty"),
        owl.get("IrreflexiveProperty"),
        owl.get("TransitiveProperty"),
    ];
    let owl_characteristic_types: Vec<_> = owl_characteristic_types
        .into_iter()
        .map(|t| t.map_err(|e| IoError::Parse(e.to_string())))
        .collect::<Result<_, _>>()?;

    for OwlProperty {
        name,
        slot: slot_def,
        domain_class,
    } in &owl_properties(schema)
    {
        let prop_iri_str = slot_iri_string(name, slot_def, schema);
        // A term of RDF, RDFS, OWL, or XSD (`slot_uri: rdfs:label`) is that
        // vocabulary's to declare, and OWL 2 DL forbids redeclaring it. A
        // domain on it would type every term that uses it.
        if crate::primitives::in_builtin_vocabulary(&prop_iri_str) {
            continue;
        }
        let prop_iri = make_iri(&prop_iri_str)?;

        let typing = ValueTyping::of_slot(slot_def, schema);

        // Determine property type
        let is_object_property = slot_def
            .annotations
            .get_str("panschema:owl_property_type")
            .map(|s| s == "ObjectProperty")
            .unwrap_or(!typing.literal);

        // rdf:type
        if is_object_property {
            triple(&mut graph, &prop_iri, rdf::type_, owl_object_property)?;
        } else {
            triple(&mut graph, &prop_iri, rdf::type_, owl_datatype_property)?;
        }

        // A term another vocabulary mints is that vocabulary's to describe:
        // a domain or range here would hold of every use of the term.
        if crate::linkml_resolve::foreign_slot_iri(name, slot_def, schema).is_some() {
            continue;
        }

        // owl:deprecated true — see the class emission above.
        if slot_def.deprecated.is_some() {
            triple(&mut graph, &prop_iri, owl_deprecated, true)?;
        }

        // OWL relationship characteristics → `rdf:type owl:<Name>Property`.
        for (set, characteristic_type) in [
            slot_def.symmetric,
            slot_def.asymmetric,
            slot_def.reflexive,
            slot_def.irreflexive,
            slot_def.transitive,
        ]
        .into_iter()
        .zip(&owl_characteristic_types)
        {
            if set {
                triple(&mut graph, &prop_iri, rdf::type_, characteristic_type)?;
            }
        }

        // rdfs:label
        let label = slot_def.annotations.label_or(name);
        triple(&mut graph, &prop_iri, rdfs::label, label.as_str())?;

        // rdfs:comment from description
        if let Some(ref description) = slot_def.description {
            triple(&mut graph, &prop_iri, rdfs::comment, description.as_str())?;
        }

        // rdfs:domain — an explicit `domain:` wins; otherwise an
        // attribute/effective slot is domained by the class that introduced
        // it (a top-level slot without an explicit domain keeps its current
        // domain-less behavior).
        let domain_name = slot_def.domain.as_deref().or(domain_class.as_deref());
        if let Some(domain) = domain_name {
            let domain_iri_str = class_iri_by_name(domain, schema);
            let domain_iri = make_iri(&domain_iri_str)?;
            triple(&mut graph, &prop_iri, rdfs::domain, &domain_iri)?;
        }

        // rdfs:range. A datatype property ranges on its custom type's
        // datatype, else on the XSD datatype its values are literals of. An
        // enum, a class the writer didn't recognize as an object property,
        // or a typo has neither, so it gets no range rather than a
        // fabricated `xsd:{name}`.
        if let Some(range) = crate::linkml_resolve::binding_range(slot_def, schema) {
            let range_iri_str = if !is_object_property {
                datatypes
                    .get(range)
                    .map(|datatype| datatype.iri.clone())
                    .or_else(|| {
                        crate::primitives::LiteralType::of(schema, range)
                            .map(|literal| literal.datatype.to_string())
                    })
            } else if schema.enums.contains_key(range) {
                Some(enum_iri_string(range, schema))
            } else {
                Some(class_iri_by_name(range, schema))
            };
            if let Some(range_iri_str) = range_iri_str {
                let range_iri = make_iri(&range_iri_str)?;
                triple(&mut graph, &prop_iri, rdfs::range, &range_iri)?;
            }
        } else if !typing.literal {
            // No single range to name: the slot accepts any member of a
            // union of classes or of enums, which OWL states as a class
            // expression over `owl:unionOf`.
            let mut named = std::collections::BTreeSet::new();
            let members = typing
                .candidates
                .iter()
                .filter(|member| named.insert(member.range))
                .filter_map(|member| {
                    if schema.enums.contains_key(member.range) {
                        Some(enum_iri_string(member.range, schema))
                    } else if schema.classes.contains_key(member.range) {
                        Some(class_iri_by_name(member.range, schema))
                    } else {
                        None
                    }
                })
                .map(|iri| make_iri(&iri))
                .collect::<Result<Vec<_>, _>>()?;
            let union_node = fresh_node();
            triple(&mut graph, &prop_iri, rdfs::range, &union_node)?;
            triple(&mut graph, &union_node, rdf::type_, owl_class)?;
            emit_rdf_list(&mut graph, &union_node, owl_union_of, members)?;
        }

        // owl:inverseOf — the inverse names another slot, so it derives the
        // way that slot's own declaration would.
        if let Some(ref inverse) = slot_def.inverse {
            let inverse_iri = make_iri(&slot_iri_by_name(inverse, schema))?;
            triple(&mut graph, &prop_iri, owl_inverse_of, &inverse_iri)?;
        }

        // rdfs:subPropertyOf — slot-level `is_a` names another slot; its
        // IRI derives the way that slot's own declaration would.
        if let Some(ref parent) = slot_def.is_a {
            let parent_iri = make_iri(&slot_iri_by_name(parent, schema))?;
            triple(&mut graph, &prop_iri, rdfs::subPropertyOf, &parent_iri)?;
        }

        emit_mappings(
            &mut graph,
            &prop_iri,
            schema,
            &slot_def.exact_mappings,
            &slot_def.close_mappings,
            &slot_def.related_mappings,
            &slot_def.narrow_mappings,
            &slot_def.broad_mappings,
        )?;

        emit_aliases_and_see_also(
            &mut graph,
            &prop_iri,
            schema,
            &slot_def.aliases,
            &slot_def.see_also,
        )?;
    }

    // Individuals
    let owl_named_individual = owl
        .get("NamedIndividual")
        .map_err(|e| IoError::Parse(e.to_string()))?;
    for OwlIndividual { id, types, label } in owl_individuals(schema) {
        let iri_key = format!("panschema:individual:{id}:_iri");
        let ind_iri_str = schema
            .annotations
            .get_str(&iri_key)
            .map(String::from)
            .unwrap_or_else(|| {
                // Same rule as instance ids: default_prefix expansion,
                // fragment only when the schema gives nothing to expand
                // against.
                crate::linkml_resolve::expand_curie(schema, id)
                    .unwrap_or_else(|| format!("{}#{}", ontology_iri_str, id))
            });
        let ind_iri = make_iri(&ind_iri_str)?;

        triple(&mut graph, &ind_iri, rdf::type_, owl_named_individual)?;
        for type_iri in types {
            triple(&mut graph, &ind_iri, rdf::type_, &make_iri(type_iri)?)?;
        }
        if let Some(label) = label {
            triple(&mut graph, &ind_iri, rdfs::label, label)?;
        }
    }

    label_blank_nodes(&graph)
}

/// A slot the OWL declares as a property, with the class that introduced
/// it when it is reached only through a class.
struct OwlProperty {
    name: String,
    slot: SlotDefinition,
    domain_class: Option<String>,
}

/// The properties the OWL declares: every top-level slot as defined, then
/// each effective slot a class reaches that no top-level slot names (an
/// attribute, or a slot reached through `is_a` or a mixin), once by name,
/// with the class that introduced it as its domain. Without the latter a
/// class would have no properties, and a SHACL `sh:path` at one would have
/// no OWL counterpart.
fn owl_properties(schema: &SchemaDefinition) -> Vec<OwlProperty> {
    let mut properties: Vec<OwlProperty> = schema
        .slots
        .iter()
        .map(|(name, slot)| OwlProperty {
            name: name.clone(),
            slot: slot.clone(),
            domain_class: None,
        })
        .collect();
    let mut seen: std::collections::BTreeSet<String> = schema.slots.keys().cloned().collect();
    for (class_name, class_def) in &schema.classes {
        for (slot_name, slot) in crate::linkml_resolve::resolve_effective_slots(class_def, schema) {
            if seen.insert(slot_name.clone()) {
                properties.push(OwlProperty {
                    name: slot_name,
                    slot,
                    domain_class: Some(class_name.clone()),
                });
            }
        }
    }
    properties
}

/// A slot at a term another vocabulary mints, whose OWL declaration
/// leaves out what the slot states of the term beyond its property type,
/// or, for a term of RDF, RDFS, OWL, or XSD, which the OWL does not
/// declare at all. The term's label, comment, aliases, and `see_also` are
/// left off by design and not reported: they document the slot, which the
/// schema docs still show, and would restate the vocabulary's own. So is
/// its range, which every slot has, and which the shapes state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignSlotOmission {
    pub slot: String,
    pub term: String,
    pub omitted: Vec<&'static str>,
}

impl ForeignSlotOmission {
    pub fn message(&self) -> String {
        let omitted = self.omitted.join(", ");
        if crate::primitives::in_builtin_vocabulary(&self.term) {
            format!(
                "slot `{}` is mapped to `{}`, a term of RDF, RDFS, OWL, or XSD, which the OWL \
                 does not declare, so it leaves out the slot's {omitted}",
                self.slot, self.term
            )
        } else {
            format!(
                "slot `{}` is mapped to `{}`, a term the schema does not mint, so its OWL \
                 declaration states only the property type and leaves out its {omitted}",
                self.slot, self.term
            )
        }
    }
}

/// Every slot at a foreign term that states a domain, a relation, a
/// characteristic, a deprecation, or a mapping the OWL leaves off the term.
pub fn foreign_slot_omissions(schema: &SchemaDefinition) -> Vec<ForeignSlotOmission> {
    owl_properties(schema)
        .into_iter()
        .filter_map(|OwlProperty { name, slot, .. }| {
            let term = crate::linkml_resolve::foreign_slot_iri(&name, &slot, schema)?;
            let omitted: Vec<&'static str> = [
                ("domain", slot.domain.is_some()),
                ("is_a", slot.is_a.is_some()),
                ("inverse", slot.inverse.is_some()),
                ("symmetric", slot.symmetric),
                ("asymmetric", slot.asymmetric),
                ("reflexive", slot.reflexive),
                ("irreflexive", slot.irreflexive),
                ("transitive", slot.transitive),
                ("deprecated", slot.deprecated.is_some()),
                ("exact_mappings", !slot.exact_mappings.is_empty()),
                ("close_mappings", !slot.close_mappings.is_empty()),
                ("related_mappings", !slot.related_mappings.is_empty()),
                ("narrow_mappings", !slot.narrow_mappings.is_empty()),
                ("broad_mappings", !slot.broad_mappings.is_empty()),
            ]
            .into_iter()
            .filter_map(|(metaslot, stated)| stated.then_some(metaslot))
            .collect();
            (!omitted.is_empty()).then_some(ForeignSlotOmission {
                slot: name,
                term,
                omitted,
            })
        })
        .collect()
}

/// A custom type the OWL declares as a datatype.
struct OwlDatatype<'a> {
    iri: String,
    definition: &'a crate::linkml::TypeDefinition,
    literal: crate::primitives::LiteralType,
    facets: DatatypeFacets<'a>,
}

/// The custom types the OWL declares as datatypes
/// ([`crate::linkml_resolve::datatype_iris`]), by name.
fn owl_datatypes(schema: &SchemaDefinition) -> BTreeMap<&str, OwlDatatype<'_>> {
    crate::linkml_resolve::datatype_iris(schema)
        .into_iter()
        .filter_map(|(name, iri)| {
            let literal = crate::primitives::LiteralType::of(schema, name)?;
            let datatype = OwlDatatype {
                iri,
                definition: &schema.types[name],
                literal,
                facets: DatatypeFacets::of(name, &literal, schema),
            };
            Some((name, datatype))
        })
        .collect()
}

/// A custom type whose pattern its OWL datatype cannot state, since XSD's
/// regular expressions have no form for it ([`crate::primitives::xsd_pattern`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnstatedPattern {
    pub type_name: String,
    pub pattern: String,
}

impl UnstatedPattern {
    pub fn message(&self) -> String {
        format!(
            "type `{}`'s pattern `{}` has no XSD form, so its OWL datatype states no \
             pattern; `verify` and the SHACL shapes still check it",
            self.type_name, self.pattern
        )
    }
}

/// Every type the OWL declares as a datatype whose pattern it cannot state.
pub fn unstated_datatype_patterns(schema: &SchemaDefinition) -> Vec<UnstatedPattern> {
    owl_datatypes(schema)
        .into_iter()
        .filter_map(|(name, datatype)| match datatype.facets.pattern {
            Some((stated, None)) => Some(UnstatedPattern {
                type_name: name.to_string(),
                pattern: stated.to_string(),
            }),
            _ => None,
        })
        .collect()
}

/// What an RDF writer of `format` drops: the cross-format gaps, each
/// pattern a type's OWL datatype cannot state, and what a slot at a
/// foreign term states beyond its property type.
pub(crate) fn owl_projection_gaps(schema: &SchemaDefinition, format: &str) -> Vec<String> {
    crate::io::unprojected_construct_gaps(schema, format)
        .into_iter()
        .chain(
            unstated_datatype_patterns(schema)
                .iter()
                .map(UnstatedPattern::message),
        )
        .chain(
            foreign_slot_omissions(schema)
                .iter()
                .map(ForeignSlotOmission::message),
        )
        .collect()
}

/// The facets a type's OWL datatype restricts its XSD datatype by, as
/// `verify` reads them of the type ([`crate::linkml_resolve::StatedFacets::of_type`]):
/// its pattern in XSD's form where OWL 2 lets the datatype take one, and
/// its bounds where its values are numbers, each a literal of the type's
/// datatype (of `xsd:decimal` where that datatype cannot hold the bound).
struct DatatypeFacets<'a> {
    /// The pattern as stated, and in XSD's form where it has one.
    pattern: Option<(&'a str, Option<String>)>,
    minimum: Option<(String, &'static str)>,
    maximum: Option<(String, &'static str)>,
}

impl<'a> DatatypeFacets<'a> {
    fn of(
        name: &str,
        literal: &crate::primitives::LiteralType,
        schema: &'a SchemaDefinition,
    ) -> Self {
        let stated = crate::linkml_resolve::StatedFacets::of_type(name, schema);
        let numeric = crate::primitives::is_numeric(literal.primitive);
        let bound = |bound: Option<crate::linkml_resolve::StatedBound<'_>>| {
            let scalar = as_authored_number(bound.filter(|_| numeric)?.value);
            if let Some(lexical) = literal.lexical(&scalar) {
                return Some((lexical.into_owned(), literal.datatype));
            }
            let lexical = crate::primitives::typed_lexical("decimal", &scalar)?;
            Some((
                lexical.into_owned(),
                crate::primitives::xsd_datatype("decimal")?,
            ))
        };
        Self {
            pattern: stated
                .pattern
                .filter(|_| literal.takes_pattern())
                .map(|pattern| (pattern.value, crate::primitives::xsd_pattern(pattern.value))),
            minimum: bound(stated.minimum),
            maximum: bound(stated.maximum),
        }
    }

    fn is_empty(&self) -> bool {
        !matches!(self.pattern, Some((_, Some(_))))
            && self.minimum.is_none()
            && self.maximum.is_none()
    }
}

/// An individual the OWL reader recorded in the schema's annotations: its
/// id, the IRIs of its types, and its `rdfs:label` when the source gave one.
struct OwlIndividual<'a> {
    id: &'a str,
    types: Vec<&'a str>,
    label: Option<&'a str>,
}

fn owl_individuals(schema: &SchemaDefinition) -> Vec<OwlIndividual<'_>> {
    let listed = |key: &str| {
        let csv = schema.annotations.get_str(key).unwrap_or_default();
        csv.split(',').map(str::trim).filter(|s| !s.is_empty())
    };
    listed("panschema:individuals")
        .map(|id| OwlIndividual {
            id,
            types: listed(&format!("panschema:individual:{id}")).collect(),
            label: schema
                .annotations
                .get_str(&format!("panschema:individual:{id}:_label")),
        })
        .collect()
}

/// A typed literal carrying one of [`crate::primitives`]' static XSD
/// datatype IRIs — table-validated, so no per-value IRI parse.
fn typed_literal<'a>(
    lexical: &'a str,
    datatype: &'static str,
) -> sophia::api::term::SimpleTerm<'a> {
    sophia::api::term::SimpleTerm::LiteralDatatype(
        sophia::api::MownStr::from(lexical),
        sophia::iri::IriRef::new_unchecked(sophia::api::MownStr::from(datatype)),
    )
}

/// Helper to create an IRI
fn make_iri(s: &str) -> IoResult<Iri<String>> {
    Iri::new(s.to_string()).map_err(|e| IoError::Parse(format!("Invalid IRI '{}': {}", s, e)))
}

/// A node of a schema graph: a term's IRI, or a blank node for structure
/// (a list cell, a property shape, a rule's condition).
type Node = sophia::api::term::SimpleTerm<'static>;

/// A new blank node. Its label is unique in this process and lasts only
/// until [`label_blank_nodes`] relabels it.
fn fresh_node() -> Node {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    blank_term(format!("s{}", NEXT.fetch_add(1, Ordering::Relaxed)))
}

/// `graph` with each blank node relabeled by where it hangs and what it
/// holds: a digest of its parent (an IRI, or the parent's own label), the
/// predicate it hangs from, and everything below it. The labels repeat
/// whatever order the schema declares things in, an edit elsewhere in the
/// schema moves none of them, and two schemas share a label only for the
/// same node holding the same structure, so concatenated N-Triples keep
/// them apart.
///
/// Every blank node a schema graph holds is structure (a list cell, a
/// property shape, a rule's condition) and hangs from exactly one parent,
/// so the graph's blank nodes form trees rooted at IRIs, which is what
/// makes this labeling, unlike a general canonicalization such as
/// RDFC-1.0, linear and free of recursion. A blank node that does not
/// hang from exactly one parent, or that no IRI is above, is refused.
fn label_blank_nodes(graph: &FastGraph) -> IoResult<FastGraph> {
    use sophia::api::term::{SimpleTerm, Term};
    use std::collections::HashMap;

    /// A term written so that no two terms share it.
    fn key(t: &Node) -> String {
        match t {
            SimpleTerm::Iri(iri) => format!("<{}>", iri.as_str()),
            SimpleTerm::BlankNode(id) => format!("_:{}", id.as_str()),
            SimpleTerm::LiteralDatatype(lexical, datatype) => {
                format!("{lexical:?}^^<{}>", datatype.as_str())
            }
            SimpleTerm::LiteralLanguage(lexical, tag, _) => {
                format!("{lexical:?}@{}", tag.as_str())
            }
            other => format!("{other:?}"),
        }
    }
    let refused = |label: &str, parents: usize| {
        IoError::Write(format!(
            "blank node `{label}` hangs from {parents} parents in a schema graph, not one"
        ))
    };

    let triples: Vec<[Node; 3]> = graph
        .triples()
        .map(|t| {
            let Ok([s, p, o]) = t;
            [s.into_term(), p.into_term(), o.into_term()]
        })
        .collect();
    let bnode = |t: &Node| t.bnode_id().map(|id| id.as_str().to_string());
    let mut children: HashMap<String, Vec<usize>> = HashMap::new();
    let mut parent: HashMap<String, usize> = HashMap::new();
    for (i, [s, _, o]) in triples.iter().enumerate() {
        if let Some(label) = bnode(s) {
            children.entry(label).or_default().push(i);
        }
        if let Some(label) = bnode(o)
            && parent.insert(label.clone(), i).is_some()
        {
            return Err(refused(&label, 2));
        }
    }
    if let Some(orphan) = children.keys().find(|label| !parent.contains_key(*label)) {
        return Err(refused(orphan, 0));
    }

    // Parents before children: the blank nodes hanging from an IRI, then
    // each one's blank children, breadth first.
    let mut roots: Vec<String> = parent
        .iter()
        .filter(|&(_, &i)| bnode(&triples[i][0]).is_none())
        .map(|(label, _)| label.clone())
        .collect();
    roots.sort();
    let mut queue = std::collections::VecDeque::from(roots);
    let mut order: Vec<String> = Vec::with_capacity(parent.len());
    while let Some(here) = queue.pop_front() {
        queue.extend(
            children
                .get(&here)
                .into_iter()
                .flatten()
                .filter_map(|&i| bnode(&triples[i][2])),
        );
        order.push(here);
    }
    let reached: std::collections::HashSet<&str> = order.iter().map(String::as_str).collect();
    if let Some(unreached) = parent
        .keys()
        .find(|label| !reached.contains(label.as_str()))
    {
        return Err(IoError::Write(format!(
            "blank node `{unreached}` hangs from no IRI in a schema graph"
        )));
    }

    // What each node holds, children first: its outgoing triples, a blank
    // child written as what it holds.
    let mut holds: HashMap<&str, String> = HashMap::new();
    for label in order.iter().rev() {
        let mut lines: Vec<String> = children
            .get(label)
            .into_iter()
            .flatten()
            .map(|&i| {
                let [_, p, o] = &triples[i];
                let o = match bnode(o) {
                    Some(child) => format!("[{}]", holds[child.as_str()]),
                    None => key(o),
                };
                format!("{} {o}", key(p))
            })
            .collect();
        lines.sort_unstable();
        holds.insert(label, digest16(&lines));
    }

    // Each node's label, parents first.
    let mut labels: HashMap<&str, Node> = HashMap::new();
    for label in &order {
        let [s, p, _] = &triples[parent[label]];
        let owner = match bnode(s) {
            Some(up) => key(&labels[up.as_str()]),
            None => key(s),
        };
        let digest = blank_node_label("node", [owner, key(p), holds[label.as_str()].clone()]);
        labels.insert(label, blank_term(digest));
    }

    // Sorted, so the graph iterates in the same order whatever order the
    // schema declared things in; RDF/XML writes in that order.
    let relabel = |t: &Node| match bnode(t) {
        Some(label) => labels[label.as_str()].clone(),
        None => t.clone(),
    };
    let mut relabeled: Vec<[Node; 3]> = triples
        .iter()
        .map(|[s, p, o]| [relabel(s), p.clone(), relabel(o)])
        .collect();
    relabeled.sort_by_cached_key(|t| t.iter().map(key).collect::<Vec<_>>());
    let mut out = FastGraph::new();
    for [s, p, o] in &relabeled {
        triple(&mut out, s, p, o)?;
    }
    Ok(out)
}

/// The OWL graph plus, when supplied, the A-box: every instance in `instances`
/// emitted as an `owl:NamedIndividual`. With `None` (or an empty set) the
/// graph is exactly [`build_rdf_graph`]'s.
pub fn build_rdf_graph_with_instances(
    schema: &SchemaDefinition,
    instances: Option<&crate::instances::InstanceSet>,
) -> IoResult<FastGraph> {
    build_rdf_graph_for_dataset(schema, instances, None)
}

/// What an instance graph states about the dataset it holds, so a reader
/// handed the file alone learns which dataset it is: the name its package
/// declares it under, the package version it ships at, and the IRI of the
/// schema it conforms to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatasetDescription {
    /// The `[[instances]]` entry's `name`.
    pub identifier: String,
    /// The declaring package's `[schema] version`.
    pub version: String,
    /// The conforming schema's `id`; `None` when the schema declares none.
    pub conforms_to: Option<String>,
}

impl DatasetDescription {
    /// Describe `declared`, read against `schema`, the schema it conforms to.
    pub fn declared(declared: &crate::source::DeclaredDataset, schema: &SchemaDefinition) -> Self {
        Self {
            identifier: declared.name.clone(),
            version: declared.version.clone(),
            conforms_to: schema.id.clone(),
        }
    }
}

/// The OWL graph, the A-box when supplied, and, when supplied, one
/// `dcat:Dataset` node describing the dataset the A-box holds. The node is
/// a blank node: a dataset has no IRI of its own to mint.
pub fn build_rdf_graph_for_dataset(
    schema: &SchemaDefinition,
    instances: Option<&crate::instances::InstanceSet>,
    dataset: Option<&DatasetDescription>,
) -> IoResult<FastGraph> {
    let mut graph = build_rdf_graph(schema)?;
    if let Some(set) = instances {
        emit_instances(&mut graph, schema, set, dataset)?;
    }
    if let Some(dataset) = dataset {
        emit_dataset_description(&mut graph, dataset)?;
    }
    Ok(graph)
}

fn emit_dataset_description(graph: &mut FastGraph, dataset: &DatasetDescription) -> IoResult<()> {
    let label = dataset_node_label(dataset);
    let node = sophia::api::term::BnodeId::new_unchecked(label.as_str());
    let [identifier, version, conforms_to] = dataset_description_predicates();
    let dataset_class = make_iri(&format!("{DCAT_NS}Dataset"))?;
    triple(graph, node, rdf::type_, dataset_class)?;
    triple(
        graph,
        node,
        make_iri(&identifier)?,
        dataset.identifier.as_str(),
    )?;
    triple(graph, node, make_iri(&version)?, dataset.version.as_str())?;
    if let Some(schema) = &dataset.conforms_to {
        triple(graph, node, make_iri(&conforms_to)?, make_iri(schema)?)?;
    }
    Ok(())
}

/// The predicates a dataset description states: its identifier, its
/// version, and the schema it conforms to.
fn dataset_description_predicates() -> [String; 3] {
    [
        format!("{DCTERMS_NS}identifier"),
        format!("{DCAT_NS}version"),
        format!("{DCTERMS_NS}conformsTo"),
    ]
}

/// A blank-node label that only this dataset's description spells, so
/// concatenated N-Triples (where labels stop being per document) keep two
/// datasets apart, and a rerun writes the same bytes.
fn dataset_node_label(dataset: &DatasetDescription) -> String {
    blank_node_label(
        "dataset",
        [
            dataset.identifier.as_str(),
            dataset.version.as_str(),
            dataset.conforms_to.as_deref().unwrap_or(""),
        ],
    )
}

/// `{kind}-` and a digest of `parts`: a label nothing else spells.
fn blank_node_label(kind: &str, parts: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    format!("{kind}-{}", digest16(parts))
}

/// The first 16 hex digits of the SHA-256 of `parts`, each ended by a NUL.
fn digest16(parts: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_ref().as_bytes());
        hasher.update([0]);
    }
    hex::encode(hasher.finalize())[..16].to_string()
}

/// A digest of what `set`'s records say: what tells two datasets apart
/// when nothing names either.
fn records_digest(set: &crate::instances::InstanceSet) -> String {
    use std::borrow::Cow;
    let parts = set.instances.iter().flat_map(|inst| {
        let values = inst.slot_values.iter().flat_map(|sv| {
            std::iter::once(Cow::Borrowed(sv.slot.as_str())).chain(
                sv.values
                    .iter()
                    .map(|value| Cow::Owned(crate::instances::value_display(value))),
            )
        });
        std::iter::once(Cow::Borrowed(inst.id.as_str()))
            .chain(inst.types.iter().map(|class| Cow::Borrowed(class.as_str())))
            .chain(values)
    });
    blank_node_label("records", parts)
}

/// The node each record of `set` is in the graph, keyed by its id: the
/// record's IRI, or a blank node for a record the data gives no identity,
/// as LinkML's own RDF has it. A blank node's label is a digest of the
/// record's place and of its dataset (the description when there is one,
/// so an edit elsewhere in the dataset moves no label; what the records
/// say otherwise), so two datasets never share a label, even once their
/// N-Triples are concatenated.
fn record_nodes<'a>(
    schema: &SchemaDefinition,
    set: &'a crate::instances::InstanceSet,
    dataset: Option<&DatasetDescription>,
) -> IoResult<std::collections::BTreeMap<&'a str, sophia::api::term::SimpleTerm<'static>>> {
    let mut dataset_label: Option<String> = None;
    set.instances
        .iter()
        .map(|inst| {
            let node = match instance_iri_string(schema, inst) {
                Some(iri) => iri_term(&iri)?,
                None => {
                    let dataset_label = dataset_label.get_or_insert_with(|| {
                        dataset.map_or_else(|| records_digest(set), dataset_node_label)
                    });
                    let label =
                        blank_node_label("record", [dataset_label.as_str(), inst.id.as_str()]);
                    blank_term(label)
                }
            };
            Ok((inst.id.as_str(), node))
        })
        .collect()
}

/// A blank node labeled `label`.
fn blank_term(label: String) -> Node {
    sophia::api::term::SimpleTerm::BlankNode(sophia::api::term::BnodeId::new_unchecked(
        sophia::api::MownStr::from(label),
    ))
}

/// `iri` as a graph term, refused when it is not an IRI.
fn iri_term(iri: &str) -> IoResult<sophia::api::term::SimpleTerm<'static>> {
    Ok(sophia::api::term::SimpleTerm::Iri(
        sophia::iri::IriRef::new_unchecked(sophia::api::MownStr::from(make_iri(iri)?.unwrap())),
    ))
}

/// The predicate a record asserts slot `name` under: the IRI of the slot as
/// the record's class resolves it, or, for a slot the class does not
/// declare, the IRI the schema gives that name.
fn instance_predicate(
    name: &str,
    def: Option<&SlotDefinition>,
    schema: &SchemaDefinition,
) -> IoResult<Iri<String>> {
    make_iri(&def.map_or_else(
        || slot_iri_by_name(name, schema),
        |def| slot_iri_string(name, def, schema),
    ))
}

/// Emit each instance as an `owl:NamedIndividual`: `rdf:type` per declared
/// class, one data-property triple per scalar slot value, and one
/// object-property triple per id reference, resolved to the referenced
/// instance's IRI. No `rdfs:label`, as LinkML's RDF writes none: a record's
/// name is a slot value, and a schema maps that slot to `rdfs:label` when it
/// wants one. A record the data gives no identity is a blank node instead,
/// typed by its class alone. A conforming scalar's literal
/// carries the datatype the slot's range implies — the same derivation the
/// SHACL writer uses for `sh:datatype`, so an integer under a float-ranged
/// slot lands as `xsd:float` and agrees with the shapes emitted from the
/// same schema. A value the range cannot faithfully type (wrong kind,
/// malformed date, `NaN` under `decimal`) emits as authored with its own
/// value-kind typing: nothing vanishes, and the mismatch stays visible to
/// the shapes and to the conformance check instead of being silently
/// converted. A value at a slot with an `any_of` is written under the
/// first range it meets ([`ValueTyping`]). A reference whose target id
/// names no instance still emits against the minted target IRI — RDF is
/// open-world, and the dangling diagnostic (not the writer) owns reporting
/// the gap.
fn emit_instances(
    graph: &mut FastGraph,
    schema: &SchemaDefinition,
    set: &crate::instances::InstanceSet,
    dataset: Option<&DatasetDescription>,
) -> IoResult<()> {
    use crate::instances::InstanceValue;

    let owl = Namespace::new_unchecked(OWL_NS);
    let owl_named_individual = owl
        .get("NamedIndividual")
        .map_err(|e| IoError::Parse(e.to_string()))?;

    // Slot IRIs and ranges resolve through each class's effective slots
    // (inherited + inline attributes), resolved once per class the records
    // name, and each slot's value typing once per class and slot.
    let mut slots_by_class: std::collections::BTreeMap<
        &str,
        std::collections::BTreeMap<String, crate::linkml::SlotDefinition>,
    > = std::collections::BTreeMap::new();
    for class_name in set.instances.iter().flat_map(|inst| &inst.types) {
        if let Some((name, class_def)) = schema.classes.get_key_value(class_name) {
            slots_by_class.entry(name.as_str()).or_insert_with(|| {
                crate::linkml_resolve::resolve_effective_slots(class_def, schema)
            });
        }
    }
    let effective_slot = |class_names: &[String], slot_name: &str| {
        class_names.iter().find_map(|class_name| {
            let (class, slots) = slots_by_class.get_key_value(class_name.as_str())?;
            let (name, def) = slots.get_key_value(slot_name)?;
            Some((*class, name.as_str(), def))
        })
    };
    let untyped = ValueTyping::default();
    let mut typings: std::collections::BTreeMap<(&str, &str), ValueTyping<'_>> =
        std::collections::BTreeMap::new();

    let node_by_id = record_nodes(schema, set, dataset)?;

    for inst in &set.instances {
        let subject = &node_by_id[inst.id.as_str()];

        if !inst.anonymous {
            triple(graph, subject, rdf::type_, owl_named_individual)?;
        }
        for class_name in &inst.types {
            if let Some(class_def) = schema.classes.get(class_name) {
                let class_iri = make_iri(&class_iri_string(class_name, class_def, schema))?;
                triple(graph, subject, rdf::type_, &class_iri)?;
            }
        }

        for sv in &inst.slot_values {
            let slot = effective_slot(&inst.types, &sv.slot);
            let predicate = instance_predicate(&sv.slot, slot.map(|(_, _, def)| def), schema)?;
            let typing = match slot {
                Some((class, name, def)) => typings
                    .entry((class, name))
                    .or_insert_with(|| ValueTyping::of_slot(def, schema)),
                None => &untyped,
            };
            for value in &sv.values {
                let InstanceValue::Scalar(scalar) = value else {
                    // References emit below from `inst.references`; a
                    // range-kind mismatch has no faithful literal form.
                    continue;
                };
                triple(graph, subject, &predicate, typing.term(scalar, schema)?)?;
            }
        }

        for reference in &inst.references {
            let slot_def = effective_slot(&inst.types, &reference.property).map(|(_, _, def)| def);
            let predicate = instance_predicate(&reference.property, slot_def, schema)?;
            let minted;
            let target = match node_by_id.get(reference.target.as_str()) {
                Some(node) => node,
                None => {
                    minted = iri_term(&resolve_reference_iri(schema, &reference.target))?;
                    &minted
                }
            };
            triple(graph, subject, &predicate, target)?;
        }
    }
    Ok(())
}

/// One range a value at a slot may be typed under.
struct Candidate<'a> {
    range: &'a str,
    /// The facets of the `any_of` branches the range sits in, which a
    /// value there has to meet.
    within: Vec<crate::validate::ValueFacets>,
    /// How a literal under `range` is typed ([`literal_range`]).
    literal: Option<crate::primitives::LiteralType>,
}

/// How a value at a slot is written: what the OWL declares the slot's
/// property to hold, what a record states for a value, and what a shape
/// asks of one all read this, so they cannot disagree.
#[derive(Default)]
struct ValueTyping<'a> {
    /// The ranges a value is typed under, in the order they are tried: the
    /// slot's own ([`crate::linkml_resolve::binding_range`]), then each branch's, with a branch's own
    /// `any_of` after it.
    candidates: Vec<Candidate<'a>>,
    /// Whether the slot's property holds literals. OWL 2 DL makes a
    /// property an object property or a datatype property, never both. A
    /// slot holds IRIs when its own range is a class or an enum, or, with
    /// no range of its own, when its `any_of` branches name only classes
    /// (the unions whose values the loader reads as references) or only
    /// enums. Under any other union an enum value is its name and a record
    /// is cited by the identifier the data gave, as `linkml-convert`
    /// writes both; a record inlined there is still a node.
    literal: bool,
    /// The class whose records the property's IRIs are, where the slot's
    /// own range is that class, and whether an integer cites them: a
    /// branch beside it is met by the value citing the record, which the
    /// IRI stands for.
    cites: Option<(&'a str, bool)>,
}

impl<'a> ValueTyping<'a> {
    fn of_slot(slot: &'a SlotDefinition, schema: &SchemaDefinition) -> Self {
        use crate::validate::ValueFacets;
        fn branches<'a>(
            slot: &'a SlotDefinition,
            schema: &SchemaDefinition,
            within: &[ValueFacets],
            into: &mut Vec<(&'a str, Vec<ValueFacets>)>,
        ) {
            for branch in &slot.any_of {
                let mut within = within.to_vec();
                within.push(ValueFacets::of(branch, schema));
                if let Some(range) = branch.range.as_deref() {
                    into.push((range, within.clone()));
                }
                branches(branch, schema, &within, into);
            }
        }
        let own = crate::linkml_resolve::binding_range(slot, schema);
        let literal = !holds_iris(&crate::linkml_resolve::value_ranges(slot, schema), schema);
        let cites = own
            .filter(|range| schema.classes.contains_key(*range))
            .map(|class| {
                (
                    class,
                    crate::linkml_resolve::cited_by_integer(class, schema),
                )
            });
        let mut ranged: Vec<_> = own.map(|range| (range, Vec::new())).into_iter().collect();
        branches(slot, schema, &[], &mut ranged);
        let candidates = ranged
            .into_iter()
            .map(|(range, within)| Candidate {
                literal: literal_range(range, literal, schema)
                    .and_then(|range| crate::primitives::LiteralType::of(schema, &range)),
                range,
                within,
            })
            .collect();
        Self {
            candidates,
            literal,
            cites,
        }
    }

    /// The term a record states for `scalar`: what the first candidate
    /// whose range types the value and whose branches' facets it meets
    /// makes of it, or else the first whose range types it, so a value
    /// that breaks every branch still gets a datatype. Otherwise the value
    /// is written as authored (a rangeless or custom-typed slot, a value
    /// no enum permits or no range can type), so nothing is invented and
    /// nothing dropped. A rule condition's `sh:hasValue` is this term too,
    /// or no record could equal it.
    fn term(
        &self,
        scalar: &crate::instances::ScalarValue,
        schema: &SchemaDefinition,
    ) -> IoResult<Node> {
        use crate::instances::ScalarValue;
        use sophia::api::term::Term;

        let mut unfitting = None;
        for candidate in &self.candidates {
            let Some(term) = stated_under(candidate, self.literal, scalar, schema) else {
                continue;
            };
            if candidate.within.iter().all(|facets| facets.meets(scalar)) {
                return term;
            }
            unfitting.get_or_insert(term);
        }
        unfitting.unwrap_or_else(|| {
            Ok(match scalar {
                ScalarValue::String(s) => s.as_str().into_term(),
                ScalarValue::Boolean(b) => b.into_term(),
                ScalarValue::Float(f) => f.into_term(),
                ScalarValue::Integer(i) => (*i as isize).into_term(),
            })
        })
    }
}

/// Whether values under `ranges` are IRIs: every range a class, or every
/// range an enum.
fn holds_iris(ranges: &[&str], schema: &SchemaDefinition) -> bool {
    !ranges.is_empty()
        && (ranges.iter().all(|r| schema.classes.contains_key(*r))
            || ranges.iter().all(|r| schema.enums.contains_key(*r)))
}

/// The term an enum's value is stated as, if the enum permits `text`: the
/// value's name where the property holds literals, else its IRI. A record
/// and an `sh:in` both state it here, so a permitted value is in the list.
fn enum_value_term(
    range: &str,
    enum_def: &crate::linkml::EnumDefinition,
    text: &str,
    literal: bool,
    schema: &SchemaDefinition,
) -> Option<IoResult<Node>> {
    use sophia::api::term::Term;
    if literal {
        let permitted = if enum_def.is_open() {
            Some(text)
        } else {
            crate::rules::permitted_value_key(enum_def, text)
        };
        permitted.map(|key| Ok(typed_literal(key, XSD_STRING).into_term()))
    } else {
        enum_value_iri(range, enum_def, text, schema).map(|iri| iri_term(&iri))
    }
}

/// What `candidate`'s range makes of `scalar`, if it types it: an enum
/// the value it permits ([`enum_value_term`]), a class the identifier that
/// cites a record (only where the property holds literals; elsewhere the
/// loader reads a reference), and a primitive a literal of its datatype.
/// An enum is asked before a primitive, so one named like a primitive
/// (`date`) never takes a datatype.
fn stated_under(
    candidate: &Candidate<'_>,
    literal: bool,
    scalar: &crate::instances::ScalarValue,
    schema: &SchemaDefinition,
) -> Option<IoResult<Node>> {
    if let Some(enum_def) = schema.enums.get(candidate.range) {
        if enum_def.is_open() && !matches!(scalar, crate::instances::ScalarValue::String(_)) {
            return None;
        }
        let authored = crate::instances::scalar_to_display(scalar);
        return enum_value_term(candidate.range, enum_def, &authored, literal, schema);
    }
    use sophia::api::term::Term;
    let literal = candidate.literal.as_ref()?;
    let lexical = literal.lexical(scalar)?;
    Some(Ok(typed_literal(&lexical, literal.datatype).into_term()))
}

const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";

/// The range a literal at `range` is typed under: `range` itself, or for a
/// class the range of the identifier a record of it is cited by. `None`
/// for a class no literal stands for: one where the property holds IRIs
/// (`cited` is false), or one with no identifier.
fn literal_range<'a>(
    range: &'a str,
    cited: bool,
    schema: &SchemaDefinition,
) -> Option<std::borrow::Cow<'a, str>> {
    let Some(class) = schema.classes.get(range) else {
        return Some(range.into());
    };
    if !cited {
        return None;
    }
    crate::linkml_resolve::cited_by_range(class, schema).map(Into::into)
}

/// Build a SHACL shapes graph from the LinkML IR: each class is its own
/// `sh:NodeShape`, with `sh:targetClass` the same IRI, as `gen-shacl` writes
/// it, and a `sh:property` shape per effective slot carrying that slot's
/// value constraints. A concrete class's shape is closed, an abstract
/// class's or a mixin's is not, as `gen-shacl` closes them, and each ignores
/// `rdf:type` and the slots only the classes under it carry, where "under"
/// is the OWL's `rdfs:subClassOf` (`is_a`, `mixins`, `subclass_of`, and the
/// parents of any class at the same IRI), so a subclass record still
/// conforms to every shape it falls under. A shape also ignores what
/// panschema itself writes on a node of the class beside slot values
/// ([`unmodeled_properties`]). Classes sharing an IRI share one shape,
/// closed only when all of them are concrete. A separate
/// artifact from the OWL graph ([`build_rdf_graph`]) — a validation shapes
/// file a SHACL engine consumes — but built from the same IRI derivation, so
/// every shape targets the class/property IRIs the OWL output declares.
///
/// SHACL Core only. Slot `range` → `sh:datatype` (scalar), `sh:class`
/// (class-valued), or `sh:in` over the value IRIs (enum-valued — the same
/// IRIs the A-box asserts, so an unpermitted value fails validation). A
/// rule condition's range is *not* closed this way: there it only says
/// what term the condition's value is (a typed literal, or an enum value's
/// IRI), and a second constraint beside the
/// condition's own `sh:hasValue` would leave a precondition nothing can
/// satisfy. `required` and
/// `minimum_cardinality` reconcile to a single `sh:minCount` (explicit
/// cardinality wins); `maximum_cardinality` → `sh:maxCount`, which a
/// single-valued slot carries as 1 (unless the schema was read from OWL,
/// where single-valued is not stated); `pattern` →
/// `sh:pattern`; `minimum_value`/`maximum_value` →
/// `sh:minInclusive`/`sh:maxInclusive`. An `any_of` → `sh:or` with one
/// member per branch, each holding the branch's range and facets, which
/// LinkML binds per branch; the count stays on the property shape, and a
/// `range` beside the union binds too unless it is the `default_range`.
/// Where the union makes the slot hold literals ([`ValueTyping`]), an enum
/// member is `sh:in` over the values' names, and a class is a member for a
/// record inlined there and another for the literal that cites one. A
/// union with a member that asks nothing is left out, since every value
/// meets it.
pub fn build_shacl_graph(schema: &SchemaDefinition) -> IoResult<FastGraph> {
    let mut graph = FastGraph::new();
    let t = ShaclTerms::new()?;

    // An OWL property holds any number of values unless it is functional,
    // which the OWL reader does not record: every slot it builds reads as
    // single-valued, and that says nothing.
    let single_valued_is_stated = !crate::owl_reader::was_read_from_owl(schema);

    let effective_by_class: BTreeMap<&str, BTreeMap<String, SlotDefinition>> = schema
        .classes
        .iter()
        .map(|(name, class_def)| {
            let effective = crate::linkml_resolve::resolve_effective_slots(class_def, schema);
            (name.as_str(), effective)
        })
        .collect();
    let paths: BTreeMap<&str, BTreeSet<String>> = effective_by_class
        .iter()
        .map(|(name, effective)| {
            let iris = effective
                .iter()
                .map(|(slot_name, slot)| slot_iri_string(slot_name, slot, schema));
            (*name, iris.collect())
        })
        .collect();
    // The OWL's subclass graph, IRI to IRI: `is_a`, `mixins`, and
    // `subclass_of` are all `rdfs:subClassOf` there, and classes sharing an
    // IRI share its parents, so a record falls under a shape no ancestor of
    // its own class names.
    let mut closures: BTreeMap<String, Closure> = BTreeMap::new();
    for (name, class_def) in &schema.classes {
        let closure = closures
            .entry(class_iri_string(name, class_def, schema))
            .or_default();
        closure.closed &= !class_def.is_abstract_or_mixin();
        closure.own.extend(paths[name.as_str()].iter().cloned());
        let named = class_def.is_a.iter().chain(&class_def.mixins);
        closure
            .parents
            .extend(named.map(|parent| class_iri_by_name(parent, schema)));
        let external = class_def.subclass_of.as_deref();
        closure
            .parents
            .extend(external.map(|iri| expand_curie_or_verbatim(schema, iri)));
    }
    for (class, predicate) in unmodeled_properties(schema) {
        if let Some(closure) = closures.get_mut(&class) {
            closure.beside.insert(predicate);
        }
    }
    let mut ignored: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (iri, closure) in &closures {
        let mut seen = BTreeSet::from([iri.as_str()]);
        let mut above = vec![iri.as_str()];
        while let Some(here) = above.pop() {
            // An IRI no class here declares has no shape and no known parent.
            let Some(ancestor) = closures.get(here) else {
                continue;
            };
            let carried = closure.own.iter().chain(&closure.beside);
            ignored
                .entry(here)
                .or_default()
                .extend(carried.map(String::as_str));
            let parents = ancestor.parents.iter().map(String::as_str);
            above.extend(parents.filter(|parent| seen.insert(parent)));
        }
    }
    for (iri, closure) in &closures {
        let shape = iri_term(iri)?;
        triple(&mut graph, &shape, &t.closed, closure.closed)?;
        let rdf_type = format!("{RDF_NS}type");
        let undeclared = ignored[iri.as_str()]
            .iter()
            .filter(|path| !closure.own.contains(**path));
        let ignored = std::iter::once(rdf_type.as_str())
            .chain(undeclared.copied())
            .map(iri_term)
            .collect::<IoResult<Vec<Node>>>()?;
        emit_rdf_list(&mut graph, &shape, &t.ignored_properties, ignored)?;
    }

    for (name, class_def) in &schema.classes {
        let shape = iri_term(&class_iri_string(name, class_def, schema))?;

        triple(&mut graph, &shape, rdf::type_, &t.node_shape)?;
        triple(&mut graph, &shape, &t.target_class, &shape)?;

        let effective = &effective_by_class[name.as_str()];
        for (slot_name, slot) in effective {
            let path = make_iri(&slot_iri_string(slot_name, slot, schema))?;
            emit_property_shape(
                &mut graph,
                &t,
                &shape,
                &path,
                schema,
                &PropertyConstraints::from_slot(slot, single_valued_is_stated, schema),
                &ValueTyping::of_slot(slot, schema),
            )?;
        }

        // `rules` → conditional shapes. A rule "if precondition then
        // postcondition" is SHACL Core's `sh:or ( [sh:not <pre>] <post> )`
        // — the shape analogue of the SQL `NOT (pre) OR (post)` the Postgres
        // writer emits. Pre/post are node shapes built from the same
        // `slot_conditions` field set (with `equals_string`/`equals_number`
        // → `sh:hasValue`).
        for rule in &class_def.rules {
            // Skip a rule that can't be a conditional shape — one-sided, an
            // empty condition side, a condition naming a slot the class
            // doesn't have, or one testing a value no shape can state.
            // Never fabricate a property IRI for a missing slot (that would
            // emit a shape rejecting all valid data); the omission is
            // surfaced by `shacl_skipped_rules` on the CLI path.
            if shacl_rule_skip_reason(rule, effective, schema).is_some() {
                continue;
            }
            let pre = rule.preconditions.as_ref().unwrap();
            let post = rule.postconditions.as_ref().unwrap();

            let pre_shape = emit_condition_shape(&mut graph, &t, pre, effective, schema)?;
            let post_shape = emit_condition_shape(&mut graph, &t, post, effective, schema)?;

            // `<class> sh:or ( [ sh:not <pre> ] <post> )`.
            let not_pre = fresh_node();
            triple(&mut graph, &not_pre, &t.not_, &pre_shape)?;
            emit_rdf_list(&mut graph, &shape, &t.or_, [not_pre, post_shape])?;
        }
    }

    label_blank_nodes(&graph)
}

/// What closes one node shape: whether every class at its IRI is concrete,
/// the paths those classes declare, what else a node of the class carries
/// ([`unmodeled_properties`]), and the IRIs the OWL makes it a subclass of.
struct Closure {
    closed: bool,
    own: BTreeSet<String>,
    beside: BTreeSet<String>,
    parents: BTreeSet<String>,
}

impl Default for Closure {
    fn default() -> Self {
        Self {
            closed: true,
            own: BTreeSet::new(),
            beside: BTreeSet::new(),
            parents: BTreeSet::new(),
        }
    }
}

/// What panschema's own graphs state about a node of a class beside its
/// slot values, as (class IRI, predicate IRI): the dataset description's
/// properties at `dcat:Dataset`, and `rdfs:label` at each type of an
/// individual read from OWL, which keeps its label. A closed shape ignores
/// these, so what panschema writes conforms to the shapes it writes.
fn unmodeled_properties(schema: &SchemaDefinition) -> Vec<(String, String)> {
    let dataset = format!("{DCAT_NS}Dataset");
    let described = dataset_description_predicates()
        .into_iter()
        .map(|predicate| (dataset.clone(), predicate));
    let labeled = owl_individuals(schema)
        .into_iter()
        .filter(|individual| individual.label.is_some())
        .flat_map(|individual| individual.types)
        .map(|class| (class.to_string(), format!("{RDFS_NS}label")));
    described.chain(labeled).collect()
}

/// The SHACL predicate IRIs the shapes graph uses, as owned `Iri<String>`
/// (so no `Namespace`/`NsTerm` lifetime threads through the builders).
struct ShaclTerms {
    node_shape: Iri<String>,
    target_class: Iri<String>,
    closed: Iri<String>,
    ignored_properties: Iri<String>,
    property: Iri<String>,
    path: Iri<String>,
    datatype: Iri<String>,
    class: Iri<String>,
    min_count: Iri<String>,
    max_count: Iri<String>,
    pattern: Iri<String>,
    min_inclusive: Iri<String>,
    max_inclusive: Iri<String>,
    has_value: Iri<String>,
    or_: Iri<String>,
    not_: Iri<String>,
    in_: Iri<String>,
    node_kind: Iri<String>,
    iri: Iri<String>,
}

impl ShaclTerms {
    fn new() -> IoResult<Self> {
        let sh = |n: &str| make_iri(&format!("{SH_NS}{n}"));
        Ok(Self {
            node_shape: sh("NodeShape")?,
            target_class: sh("targetClass")?,
            closed: sh("closed")?,
            ignored_properties: sh("ignoredProperties")?,
            property: sh("property")?,
            path: sh("path")?,
            datatype: sh("datatype")?,
            class: sh("class")?,
            min_count: sh("minCount")?,
            max_count: sh("maxCount")?,
            pattern: sh("pattern")?,
            min_inclusive: sh("minInclusive")?,
            max_inclusive: sh("maxInclusive")?,
            has_value: sh("hasValue")?,
            or_: sh("or")?,
            not_: sh("not")?,
            in_: sh("in")?,
            node_kind: sh("nodeKind")?,
            iri: sh("IRI")?,
        })
    }
}

/// The value-constraint fields a property shape projects, drawn from either
/// a full slot ([`from_slot`]) or a rule's `slot_condition` matcher
/// ([`from_condition`], which adds the `equals_*` → `sh:hasValue` checks a
/// precondition needs). One mapping, so base slots and rule conditions
/// can't drift.
///
/// [`from_slot`]: PropertyConstraints::from_slot
/// [`from_condition`]: PropertyConstraints::from_condition
#[derive(Default)]
struct PropertyConstraints<'a> {
    range: Option<&'a str>,
    required: bool,
    pattern: Option<&'a str>,
    min_value: Option<f64>,
    max_value: Option<f64>,
    min_cardinality: Option<u32>,
    max_cardinality: Option<u32>,
    equals_string: Option<&'a str>,
    equals_number: Option<f64>,
    /// `value_presence` — PRESENT is "at least one value" (`sh:minCount 1`),
    /// ABSENT is "no values" (`sh:maxCount 0`).
    value_presence: Option<crate::linkml::ValuePresence>,
    /// A slot's or a condition's `any_of`: the value satisfies at least one
    /// alternative, emitted as `sh:or` over per-alternative constraint
    /// shapes.
    any_of: Vec<PropertyConstraints<'a>>,
    /// Whether an enum `range` should close the value set with `sh:in`.
    ///
    /// True for a slot's own property shape, which is where the range is a
    /// constraint. False inside a rule-condition shape: adding `sh:in`
    /// there would contradict the condition's own `sh:hasValue` — leaving a
    /// precondition nothing can satisfy, which makes the whole rule
    /// vacuously true instead of enforced.
    close_enum_range: bool,
}

impl<'a> PropertyConstraints<'a> {
    /// `single_valued_is_stated` is whether a slot not marked multivalued
    /// was read as single-valued, which bounds it to one value.
    fn from_slot(
        slot: &'a SlotDefinition,
        single_valued_is_stated: bool,
        schema: &'a SchemaDefinition,
    ) -> Self {
        let cardinality = crate::linkml_resolve::effective_cardinality(slot);
        let single_valued = single_valued_is_stated && !cardinality.multivalued;
        Self {
            range: crate::linkml_resolve::binding_range(slot, schema),
            required: cardinality.required,
            min_cardinality: cardinality.min,
            // A single-valued slot holds at most one value, as `gen-shacl`
            // bounds it.
            max_cardinality: cardinality.max.or(single_valued.then_some(1)),
            ..Self::from_branch(
                slot,
                crate::linkml_resolve::slot_facets(slot, schema),
                schema,
            )
        }
    }

    /// A slot's value constraints apart from its count, or one branch of
    /// its `any_of`, whose range and facets LinkML binds per branch.
    fn from_branch(
        branch: &'a SlotDefinition,
        facets: crate::linkml_resolve::StatedFacets<'a>,
        schema: &'a SchemaDefinition,
    ) -> Self {
        Self {
            range: crate::linkml_resolve::binding_range(branch, schema),
            pattern: facets.pattern.map(|stated| stated.value),
            min_value: facets.bounds().0,
            max_value: facets.bounds().1,
            any_of: branch
                .any_of
                .iter()
                .map(|branch| {
                    Self::from_branch(
                        branch,
                        crate::linkml_resolve::branch_facets(branch, schema),
                        schema,
                    )
                })
                .collect(),
            close_enum_range: true,
            ..Default::default()
        }
    }

    fn from_condition(cond: &'a crate::linkml::SlotCondition) -> Self {
        Self {
            range: cond.range.as_deref(),
            required: cond.required,
            pattern: cond.pattern.as_deref(),
            min_value: cond.minimum_value,
            max_value: cond.maximum_value,
            min_cardinality: cond.minimum_cardinality,
            max_cardinality: cond.maximum_cardinality,
            equals_string: cond.equals_string.as_deref(),
            equals_number: cond.equals_number,
            value_presence: cond.value_presence,
            any_of: cond.any_of.iter().map(Self::from_condition).collect(),
            // A condition's range types its literals; it does not re-assert
            // the slot's value set. The class-level property shape already
            // carries that, and duplicating it here would contradict the
            // condition's own `sh:hasValue`.
            close_enum_range: false,
        }
    }

    /// Take `slot`'s range when the condition states none of its own.
    fn with_slot(mut self, slot: &'a SlotDefinition, schema: &SchemaDefinition) -> Self {
        self.range = self
            .range
            .or_else(|| crate::linkml_resolve::binding_range(slot, schema));
        self.any_of = self
            .any_of
            .into_iter()
            .map(|alt| alt.with_slot(slot, schema))
            .collect();
        self
    }
}

/// A `rules` entry [`build_shacl_graph`] can't project to a conditional
/// shape, and why — the SHACL analogue of `postgres_writer::SkippedRule`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaclSkippedRule {
    pub class: String,
    /// The rule's title, or `rule #<n>` (its position) when it has none.
    pub rule: String,
    pub reason: String,
}

/// Rules the SHACL writer can't emit as a conditional shape, with a
/// diagnostic naming each. A rule is skipped when it has only one of
/// pre/postconditions, an empty condition side, a condition naming a slot
/// the class doesn't have (which would otherwise fabricate a property IRI
/// for a nonexistent slot), or a condition testing the value that cites a
/// record at a slot whose records the shapes state as IRIs. Shares [`shacl_rule_skip_reason`] with
/// `build_shacl_graph`, so it reports exactly the rules the writer drops.
pub fn shacl_skipped_rules(schema: &SchemaDefinition) -> Vec<ShaclSkippedRule> {
    let mut out = Vec::new();
    for (class_name, class) in &schema.classes {
        if class.rules.is_empty() {
            continue;
        }
        let effective = crate::linkml_resolve::resolve_effective_slots(class, schema);
        for (i, rule) in class.rules.iter().enumerate() {
            if let Some(reason) = shacl_rule_skip_reason(rule, &effective, schema) {
                out.push(ShaclSkippedRule {
                    class: class_name.clone(),
                    rule: crate::rules::rule_label(rule, i),
                    reason,
                });
            }
        }
    }
    out
}

/// Emit one side of a rule (pre or post) as a new node shape, and return it:
/// a property shape per `slot_conditions` entry, plus — when the condition
/// carries `any_of` alternatives — an `sh:or` over recursively-emitted
/// alternative condition-set shapes. A shape conforms
/// when all its property shapes hold AND at least one alternative holds,
/// which is exactly LinkML's conjunction of `slot_conditions` with `any_of`.
fn emit_condition_shape(
    graph: &mut FastGraph,
    t: &ShaclTerms,
    conditions: &crate::linkml::RuleConditions,
    effective: &std::collections::BTreeMap<String, SlotDefinition>,
    schema: &SchemaDefinition,
) -> IoResult<Node> {
    let cond = fresh_node();
    for (slot, slot_condition) in &conditions.slot_conditions {
        let def = effective
            .get(slot)
            .expect("skip check guarantees the slot resolves");
        let path = make_iri(&slot_iri_string(slot, def, schema))?;
        emit_property_shape(
            graph,
            t,
            &cond,
            &path,
            schema,
            &PropertyConstraints::from_condition(slot_condition).with_slot(def, schema),
            // The slot's ranges make `sh:hasValue` the term a record states.
            &ValueTyping::of_slot(def, schema),
        )?;
    }
    let alts = conditions
        .any_of
        .iter()
        .map(|alt| emit_condition_shape(graph, t, alt, effective, schema))
        .collect::<IoResult<Vec<_>>>()?;
    emit_rdf_list(graph, &cond, &t.or_, alts)?;
    Ok(cond)
}

/// Why the SHACL writer skips `rule`, or `None` if it emits a conditional
/// shape. `effective` is the class's effective slots. Shared by
/// `build_shacl_graph` (skip decision) and [`shacl_skipped_rules`]
/// (diagnostic), so the two can't disagree.
///
/// A condition testing the value that cites a record (its `equals_*`,
/// `pattern`, or bounds) has no shape where the record is stated as its
/// IRI: the IRI does not spell that value, and depends on the dataset the
/// record is in.
fn shacl_rule_skip_reason(
    rule: &crate::linkml::ClassRule,
    effective: &std::collections::BTreeMap<String, SlotDefinition>,
    schema: &SchemaDefinition,
) -> Option<String> {
    fn tests_value(condition: &crate::linkml::SlotCondition) -> bool {
        condition.equals_string.is_some()
            || condition.equals_number.is_some()
            || condition.pattern.is_some()
            || condition.minimum_value.is_some()
            || condition.maximum_value.is_some()
            || condition.any_of.iter().any(tests_value)
    }
    fn side_reason(
        conditions: &crate::linkml::RuleConditions,
        effective: &std::collections::BTreeMap<String, SlotDefinition>,
        schema: &SchemaDefinition,
    ) -> Option<String> {
        if conditions.slot_conditions.is_empty() && conditions.any_of.is_empty() {
            return Some(
                "a precondition or postcondition has neither slot_conditions nor any_of"
                    .to_string(),
            );
        }
        for (slot, condition) in &conditions.slot_conditions {
            let Some(def) = effective.get(slot) else {
                return Some(format!(
                    "references slot `{slot}`, which the class does not have"
                ));
            };
            let ranges = crate::linkml_resolve::value_ranges(def, schema);
            let holds_records =
                !ranges.is_empty() && ranges.iter().all(|r| schema.classes.contains_key(*r));
            if holds_records && tests_value(condition) {
                return Some(format!(
                    "tests the value citing a record at slot `{slot}`, whose records the \
                         shapes state as IRIs"
                ));
            }
        }
        conditions
            .any_of
            .iter()
            .find_map(|alt| side_reason(alt, effective, schema))
    }

    match (&rule.preconditions, &rule.postconditions) {
        (Some(pre), Some(post)) => {
            side_reason(pre, effective, schema).or_else(|| side_reason(post, effective, schema))
        }
        _ => Some(
            "a SHACL conditional shape needs both preconditions and postconditions".to_string(),
        ),
    }
}

/// Insert one triple, mapping the graph's mutation error into [`IoError`].
///
/// The builders below assert around seventy triples, and spelling the
/// error mapping at each site buries the triple under plumbing.
fn triple<S, P, O>(graph: &mut FastGraph, s: S, p: P, o: O) -> IoResult<()>
where
    S: sophia::api::term::Term,
    P: sophia::api::term::Term,
    O: sophia::api::term::Term,
{
    graph
        .insert(s, p, o)
        .map_err(|e| IoError::Write(e.to_string()))?;
    Ok(())
}

/// Emit one `sh:property` shape: link it to `shape`, set its `sh:path`, and
/// project each constraint the field set carries. `range` → `sh:class`
/// (class-valued), `sh:in` (an enum), or `sh:datatype` (scalar);
/// `required`/cardinality → `sh:minCount`/`sh:maxCount`; `pattern` →
/// `sh:pattern`; value bounds → `sh:minInclusive`/`sh:maxInclusive`;
/// `equals_*` → `sh:hasValue`; `any_of` → `sh:or` over member shapes.
fn emit_property_shape(
    graph: &mut FastGraph,
    t: &ShaclTerms,
    shape: &Node,
    path: &Iri<String>,
    schema: &SchemaDefinition,
    c: &PropertyConstraints<'_>,
    typing: &ValueTyping<'_>,
) -> IoResult<()> {
    let prop_shape = fresh_node();
    triple(graph, shape, &t.property, &prop_shape)?;
    triple(graph, &prop_shape, &t.path, path)?;
    let above = Above {
        typing,
        cited: false,
        typed: false,
        text: true,
    };
    emit_constraint_fields(graph, t, &prop_shape, schema, c, above)
}

/// What the shapes above a member already settle for it.
#[derive(Clone, Copy)]
struct Above<'t> {
    /// How the slot's values are written: whether they are literals, and
    /// the term an `equals_string` or `equals_number` names.
    typing: &'t ValueTyping<'t>,
    /// Whether this member spells its class range as the literal that
    /// cites a record, not as the record's node.
    cited: bool,
    /// Whether a shape above states a datatype. A literal has one, so a
    /// member under it states none: a slot's `float` and a branch's
    /// `integer` both admit `5`, which no literal meets as two datatypes.
    typed: bool,
    /// Whether a value under the datatype stated above is text. A pattern
    /// binds text alone, as LinkML's validator and `verify` read one, where
    /// `sh:pattern` tests any literal's lexical form, so it is stated only
    /// of text.
    text: bool,
}

/// Emit `c`'s value constraints onto `node` — the body shared by a full
/// property shape and each `sh:or` alternative (which applies to the same
/// value nodes and so carries no `sh:path` of its own). Slot-level
/// `any_of` recurses here: alternatives become an `sh:or` list of
/// constraint shapes.
fn emit_constraint_fields(
    graph: &mut FastGraph,
    t: &ShaclTerms,
    prop_shape: &Node,
    schema: &SchemaDefinition,
    c: &PropertyConstraints<'_>,
    above: Above<'_>,
) -> IoResult<()> {
    let literal = above.typing.literal;
    let mut typed = above.typed;
    let mut text = above.text;
    if let Some(range) = c.range {
        if let Some(enum_def) = schema.enums.get(range) {
            // An enum range closes the value set over the terms the A-box
            // states for its values, so an unlisted value fails validation
            // instead of passing unconstrained. An enum that lists none
            // has no set to close, only the kind of term its values are.
            if c.close_enum_range && enum_def.is_open() {
                if !literal {
                    triple(graph, prop_shape, &t.node_kind, &t.iri)?;
                } else if !typed {
                    triple(graph, prop_shape, &t.datatype, &make_iri(XSD_STRING)?)?;
                    typed = true;
                    text = true;
                }
            } else if c.close_enum_range {
                let values = enum_def
                    .permissible_values
                    .keys()
                    .filter_map(|key| enum_value_term(range, enum_def, key, literal, schema))
                    .collect::<IoResult<Vec<Node>>>()?;
                emit_rdf_list(graph, prop_shape, &t.in_, values)?;
            }
            // `sh:pattern` would test the IRI, not the value it names.
            if c.close_enum_range && !literal {
                text = false;
            }
        } else if !above.cited
            && let Some(target) = schema.classes.get(range)
        {
            let target_iri = make_iri(&class_iri_string(range, target, schema))?;
            triple(graph, prop_shape, &t.class, &target_iri)?;
        } else if let Some(stated) = literal_range(range, above.cited, schema)
            .and_then(|range| crate::primitives::LiteralType::of(schema, &range))
        {
            // Only a range that reaches a built-in primitive gets an
            // `sh:datatype`; a typo has none, so emit none rather than a
            // fabricated `xsd:{name}`.
            if !typed {
                triple(graph, prop_shape, &t.datatype, &make_iri(stated.datatype)?)?;
                text = crate::primitives::is_text(stated.primitive);
            }
            typed = true;
        }
    }
    // `required` and `minimum_cardinality` are two spellings of the same
    // lower bound; emitting a `sh:minCount` for each would contradict itself.
    // A slot's pair arrives already reconciled by `effective_cardinality`
    // (so an identifier's bound is at least one); a rule condition's arrives
    // raw, and taking the explicit bound over the flag gives it the same
    // precedence.
    // `value_presence` folds into the same bounds: PRESENT is a lower
    // bound of 1 ("at least one value"), ABSENT an upper bound of 0.
    let presence_min = u32::from(matches!(
        c.value_presence,
        Some(crate::linkml::ValuePresence::Present)
    ));
    let effective_min = c
        .min_cardinality
        .unwrap_or(u32::from(c.required))
        .max(presence_min);
    if effective_min > 0 {
        triple(graph, prop_shape, &t.min_count, effective_min as i32)?;
    }
    let effective_max = if matches!(c.value_presence, Some(crate::linkml::ValuePresence::Absent)) {
        Some(0)
    } else {
        c.max_cardinality
    };
    if let Some(max) = effective_max {
        triple(graph, prop_shape, &t.max_count, max as i32)?;
    }
    if let Some(pattern) = c.pattern
        && text
    {
        triple(graph, prop_shape, &t.pattern, pattern)?;
    }
    if let Some(min) = c.min_value {
        triple(graph, prop_shape, &t.min_inclusive, min)?;
    }
    if let Some(max) = c.max_value {
        triple(graph, prop_shape, &t.max_inclusive, max)?;
    }
    // `sh:hasValue` is term equality, so it names the term a record states
    // for the value under the slot's ranges.
    let equals = c
        .equals_string
        .map(|v| crate::instances::ScalarValue::String(v.to_string()))
        .into_iter()
        .chain(c.equals_number.map(as_authored_number));
    for scalar in equals {
        triple(
            graph,
            prop_shape,
            &t.has_value,
            above.typing.term(&scalar, schema)?,
        )?;
    }
    if c.any_of.is_empty() {
        return Ok(());
    }
    let mut members = FastGraph::new();
    let mut alts = Vec::new();
    for alt in &c.any_of {
        // Where the property holds IRIs for its own class range, a scalar
        // branch is met by the record whose citing value it admits, as
        // LinkML's validator reads that value. The branch's facets apply
        // to the value, which the IRI does not spell, so they are left to
        // `verify`.
        if let Some((class, by_integer)) = above.typing.cites
            && admits_citation(alt, by_integer, schema)
        {
            let member = fresh_node();
            let target = &schema.classes[class];
            let target_iri = make_iri(&class_iri_string(class, target, schema))?;
            triple(&mut members, &member, &t.class, &target_iri)?;
            alts.push(member);
            continue;
        }
        // Where the property holds literals, a class branch is met by a
        // record inlined there, which is a node, or by the literal that
        // cites one, so it is a member for each.
        let citable = literal
            && alt.range.is_some_and(|range| {
                schema.classes.contains_key(range) && literal_range(range, true, schema).is_some()
            });
        for cited in [false].into_iter().chain(citable.then_some(true)) {
            let member = fresh_node();
            let below = Above {
                cited,
                typed,
                text,
                ..above
            };
            emit_constraint_fields(&mut members, t, &member, schema, alt, below)?;
            alts.push(member);
        }
    }
    // A member that asks nothing is met by every value, and so is a union
    // holding one, so it is not written.
    let asks = |member: &Node| {
        use sophia::api::graph::Graph;
        use sophia::api::term::matcher::Any;
        members
            .triples_matching([member], Any, Any)
            .next()
            .is_some()
    };
    if !alts.iter().all(asks) {
        return Ok(());
    }
    {
        use sophia::api::graph::{Graph, MutableGraph};
        graph
            .insert_all(members.triples())
            .map_err(|e| IoError::Write(e.to_string()))?;
    }
    emit_rdf_list(graph, prop_shape, &t.or_, alts)
}

/// Whether a scalar branch admits the kind of value citing a record, an
/// integer where `by_integer` and a string otherwise: its range is none,
/// one nothing types, or one of that kind, and one of its own `any_of`
/// admits it too. A class or an enum is no scalar branch.
fn admits_citation(
    branch: &PropertyConstraints,
    by_integer: bool,
    schema: &SchemaDefinition,
) -> bool {
    use crate::instances::ScalarValue;
    let citation = if by_integer {
        ScalarValue::Integer(0)
    } else {
        ScalarValue::String(String::new())
    };
    let admits_kind = match branch.range {
        None => true,
        Some(range) if schema.classes.contains_key(range) || schema.enums.contains_key(range) => {
            false
        }
        Some(range) => crate::primitives::effective_primitive(schema, range)
            .is_none_or(|primitive| crate::primitives::kind_matches(primitive, &citation)),
    };
    admits_kind
        && (branch.any_of.is_empty()
            || branch
                .any_of
                .iter()
                .any(|within| admits_citation(within, by_integer, schema)))
}

/// `n` as data spells it: a whole number is an integer, as far as an
/// `f64` holds every integer exactly.
fn as_authored_number(n: f64) -> crate::instances::ScalarValue {
    use crate::instances::ScalarValue;
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        ScalarValue::Integer(n as i64)
    } else {
        ScalarValue::Float(n)
    }
}

/// Attach `members` to `subject` under `predicate` as an RDF list of blank
/// cells. Nothing is written for no members: `sh:in ()` or `sh:or ()`
/// would say nothing useful.
fn emit_rdf_list<S, P, M>(
    graph: &mut FastGraph,
    subject: S,
    predicate: P,
    members: impl IntoIterator<Item = M>,
) -> IoResult<()>
where
    S: sophia::api::term::Term,
    P: sophia::api::term::Term,
    M: sophia::api::term::Term,
{
    let members: Vec<M> = members.into_iter().collect();
    let cells: Vec<Node> = members.iter().map(|_| fresh_node()).collect();
    let Some(first) = cells.first() else {
        return Ok(());
    };
    triple(graph, subject, predicate, first)?;
    for (j, (cell, member)) in cells.iter().zip(members).enumerate() {
        triple(graph, cell, rdf::first, member)?;
        match cells.get(j + 1) {
            Some(next) => triple(graph, cell, rdf::rest, next)?,
            None => triple(graph, cell, rdf::rest, rdf::nil)?,
        }
    }
    Ok(())
}

// ============================================================================
// JSON-LD Writer
// ============================================================================

/// Writer for JSON-LD format
#[derive(Default)]
pub struct JsonLdWriter {
    /// Optional A-box: when set, each instance emits as an
    /// `owl:NamedIndividual` alongside the T-box.
    instances: Option<crate::instances::InstanceSet>,
    /// Optional description of the dataset the A-box holds.
    dataset: Option<DatasetDescription>,
}

impl JsonLdWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach an A-box; the output becomes a self-contained knowledge
    /// graph (schema + individuals).
    pub fn with_instances(mut self, set: crate::instances::InstanceSet) -> Self {
        self.instances = Some(set);
        self
    }

    /// Name the dataset the attached A-box holds; `None` names none.
    pub fn with_dataset(mut self, dataset: Option<DatasetDescription>) -> Self {
        self.dataset = dataset;
        self
    }
}

impl Writer for JsonLdWriter {
    fn write(&self, schema: &SchemaDefinition, output: &Path) -> IoResult<()> {
        let graph =
            build_rdf_graph_for_dataset(schema, self.instances.as_ref(), self.dataset.as_ref())?;

        use sophia::jsonld::serializer::JsonLdSerializer;

        crate::io::ensure_output_parent(output)?;
        let file = File::create(output).map_err(IoError::Io)?;
        let writer = BufWriter::new(file);

        let mut serializer = JsonLdSerializer::new(writer);

        // JSON-LD serializer works with quads (datasets), so convert graph to dataset
        let dataset = graph.as_dataset();
        serializer
            .serialize_dataset(&dataset)
            .map_err(|e| IoError::Write(format!("JSON-LD serialization failed: {}", e)))?;

        Ok(())
    }

    fn format_id(&self) -> &str {
        "jsonld"
    }

    fn projection_gaps(&self, schema: &SchemaDefinition) -> Vec<String> {
        crate::rdf_serializers::owl_projection_gaps(schema, self.format_id())
    }
}

// ============================================================================
// RDF/XML Writer
// ============================================================================

/// Writer for RDF/XML format
#[derive(Default)]
pub struct RdfXmlWriter {
    /// Optional A-box: when set, each instance emits as an
    /// `owl:NamedIndividual` alongside the T-box.
    instances: Option<crate::instances::InstanceSet>,
    /// Optional description of the dataset the A-box holds.
    dataset: Option<DatasetDescription>,
}

impl RdfXmlWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach an A-box; the output becomes a self-contained knowledge
    /// graph (schema + individuals).
    pub fn with_instances(mut self, set: crate::instances::InstanceSet) -> Self {
        self.instances = Some(set);
        self
    }

    /// Name the dataset the attached A-box holds; `None` names none.
    pub fn with_dataset(mut self, dataset: Option<DatasetDescription>) -> Self {
        self.dataset = dataset;
        self
    }
}

impl Writer for RdfXmlWriter {
    fn write(&self, schema: &SchemaDefinition, output: &Path) -> IoResult<()> {
        let graph =
            build_rdf_graph_for_dataset(schema, self.instances.as_ref(), self.dataset.as_ref())?;

        use sophia::xml::serializer::RdfXmlSerializer;

        crate::io::ensure_output_parent(output)?;
        let file = File::create(output).map_err(IoError::Io)?;
        let writer = BufWriter::new(file);

        let mut serializer = RdfXmlSerializer::new(writer);

        serializer
            .serialize_graph(&graph)
            .map_err(|e| IoError::Write(format!("RDF/XML serialization failed: {}", e)))?;

        Ok(())
    }

    fn format_id(&self) -> &str {
        "rdfxml"
    }

    fn projection_gaps(&self, schema: &SchemaDefinition) -> Vec<String> {
        crate::rdf_serializers::owl_projection_gaps(schema, self.format_id())
    }
}

// ============================================================================
// N-Triples Writer
// ============================================================================

/// Writer for N-Triples format
#[derive(Default)]
pub struct NTriplesWriter {
    /// Optional A-box: when set, each instance emits as an
    /// `owl:NamedIndividual` alongside the T-box.
    instances: Option<crate::instances::InstanceSet>,
    /// Optional description of the dataset the A-box holds.
    dataset: Option<DatasetDescription>,
}

impl NTriplesWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach an A-box; the output becomes a self-contained knowledge
    /// graph (schema + individuals).
    pub fn with_instances(mut self, set: crate::instances::InstanceSet) -> Self {
        self.instances = Some(set);
        self
    }

    /// Name the dataset the attached A-box holds; `None` names none.
    pub fn with_dataset(mut self, dataset: Option<DatasetDescription>) -> Self {
        self.dataset = dataset;
        self
    }
}

impl Writer for NTriplesWriter {
    fn write(&self, schema: &SchemaDefinition, output: &Path) -> IoResult<()> {
        let graph =
            build_rdf_graph_for_dataset(schema, self.instances.as_ref(), self.dataset.as_ref())?;

        use sophia::turtle::serializer::nt::NTriplesSerializer;

        crate::io::ensure_output_parent(output)?;
        let file = File::create(output).map_err(IoError::Io)?;
        let writer = BufWriter::new(file);

        let mut serializer = NTriplesSerializer::new(writer);

        serializer
            .serialize_graph(&graph)
            .map_err(|e| IoError::Write(format!("N-Triples serialization failed: {}", e)))?;

        Ok(())
    }

    fn format_id(&self) -> &str {
        "ntriples"
    }

    fn projection_gaps(&self, schema: &SchemaDefinition) -> Vec<String> {
        crate::rdf_serializers::owl_projection_gaps(schema, self.format_id())
    }
}

/// Test helpers shared by the RDF writers' tests: an independent store
/// (oxigraph) to load their output into and query.
#[cfg(test)]
pub(crate) mod oracle {
    /// Run a SPARQL ASK against `store`.
    pub(crate) fn ask(store: &oxigraph::store::Store, query: &str) -> bool {
        use oxigraph::sparql::{QueryResults, SparqlEvaluator};
        match SparqlEvaluator::new()
            .parse_query(query)
            .unwrap_or_else(|e| panic!("invalid SPARQL query: {e}\n\n{query}"))
            .on_store(store)
            .execute()
            .expect("query execution failed")
        {
            QueryResults::Boolean(b) => b,
            QueryResults::Solutions(_) => panic!("expected an ASK result, got Solutions\n{query}"),
            QueryResults::Graph(_) => panic!("expected an ASK result, got Graph\n{query}"),
        }
    }

    /// Load `content` into a fresh store, panicking with the content when it
    /// does not parse.
    pub(crate) fn load(format: oxigraph::io::RdfFormat, content: &str) -> oxigraph::store::Store {
        let store = oxigraph::store::Store::new().expect("store");
        store
            .load_from_slice(format, content)
            .unwrap_or_else(|e| panic!("does not load: {e}\n\n{content}"));
        store
    }

    /// The sorted values `?v` takes in `query`'s solutions: an IRI as itself,
    /// a literal as its lexical form.
    pub(crate) fn select(store: &oxigraph::store::Store, query: &str) -> Vec<String> {
        use oxigraph::model::Term;
        use oxigraph::sparql::{QueryResults, SparqlEvaluator};
        let QueryResults::Solutions(rows) = SparqlEvaluator::new()
            .parse_query(query)
            .unwrap_or_else(|e| panic!("invalid SPARQL query: {e}\n\n{query}"))
            .on_store(store)
            .execute()
            .expect("query execution failed")
        else {
            panic!("expected solutions\n{query}");
        };
        let mut values: Vec<String> = rows
            .map(|row| match row.expect("row").get("v") {
                Some(Term::NamedNode(n)) => n.as_str().to_string(),
                Some(Term::Literal(l)) => l.value().to_string(),
                Some(other) => other.to_string(),
                None => String::new(),
            })
            .collect();
        values.sort();
        values
    }

    /// Every IRI `store` holds in `namespace`, written without it.
    pub(crate) fn named_in(store: &oxigraph::store::Store, namespace: &str) -> Vec<String> {
        use oxigraph::model::{NamedOrBlankNode, Term};
        let mut names: Vec<String> = store
            .iter()
            .map(|quad| quad.expect("quad"))
            .flat_map(|quad| {
                let subject = match quad.subject {
                    NamedOrBlankNode::NamedNode(n) => Some(n.into_string()),
                    _ => None,
                };
                let object = match quad.object {
                    Term::NamedNode(n) => Some(n.into_string()),
                    _ => None,
                };
                [subject, Some(quad.predicate.into_string()), object]
            })
            .flatten()
            .filter_map(|iri| iri.strip_prefix(namespace).map(str::to_string))
            .collect();
        names.sort();
        names.dedup();
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linkml::{ClassDefinition, SlotDefinition};
    use std::fs;
    use tempfile::TempDir;

    // ========== A-box emission ==========

    /// Build the wine-shaped schema + one grounded instance pair inline:
    /// a container, a Bottle with an id, a float-ranged score, and a
    /// reference to a Rack.
    fn abox_fixture() -> (SchemaDefinition, crate::instances::InstanceSet) {
        let mut schema = SchemaDefinition::new("cellar");
        schema.id = Some("https://example.org/cellar".to_string());
        schema.default_prefix = Some("cellar".to_string());
        schema.prefixes.insert(
            "cellar".to_string(),
            "https://example.org/cellar/".to_string(),
        );
        let mut container = ClassDefinition::new("Cellar");
        container.tree_root = true;
        let mut bottles = SlotDefinition::new("bottles");
        bottles.range = Some("Bottle".to_string());
        bottles.multivalued = Some(true);
        container.attributes.insert("bottles".to_string(), bottles);
        let mut racks = SlotDefinition::new("racks");
        racks.range = Some("Rack".to_string());
        racks.multivalued = Some(true);
        container.attributes.insert("racks".to_string(), racks);
        schema.classes.insert("Cellar".to_string(), container);

        let mut bottle = ClassDefinition::new("Bottle");
        let mut id = SlotDefinition::new("id");
        id.identifier = true;
        bottle.attributes.insert("id".to_string(), id.clone());
        let mut score = SlotDefinition::new("score");
        score.range = Some("float".to_string());
        bottle.attributes.insert("score".to_string(), score);
        let mut stored_in = SlotDefinition::new("stored_in");
        stored_in.range = Some("Rack".to_string());
        bottle.attributes.insert("stored_in".to_string(), stored_in);
        schema.classes.insert("Bottle".to_string(), bottle);

        let mut rack = ClassDefinition::new("Rack");
        rack.attributes.insert("id".to_string(), id);
        schema.classes.insert("Rack".to_string(), rack);

        let data: serde_norway::Value = serde_norway::from_str(
            "bottles:\n  - id: b1\n    score: 4\n    stored_in: r1\nracks:\n  - id: r1\n",
        )
        .unwrap();
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        (schema, set)
    }

    #[test]
    fn an_undeclared_class_uri_mints_via_default_prefix_like_linkml_does() {
        // LinkML's rule: an element without an explicit URI gets
        // `{default_prefix}:{Name}`. Minting anything else means the same
        // schema yields different IRIs here than through linkml-runtime, and
        // cross-tool joins fail silently.
        let (schema, _) = abox_fixture();
        let bottle = schema.classes.get("Bottle").expect("Bottle");
        assert_eq!(
            class_iri_string("Bottle", bottle, &schema),
            "https://example.org/cellar/Bottle",
            "class fallback expands against default_prefix, not id#fragment"
        );
        let score = bottle.attributes.get("score").expect("score");
        assert_eq!(
            slot_iri_string("score", score, &schema),
            "https://example.org/cellar/score",
            "slot fallback follows the same rule"
        );
        assert_eq!(
            enum_iri_string("Color", &schema),
            "https://example.org/cellar/Color",
            "enum fallback follows the same rule"
        );
    }

    #[test]
    fn without_a_default_prefix_the_fragment_fallback_remains() {
        // A schema that declares no default_prefix gives LinkML nothing to
        // expand against either; the fragment form is the stable fallback.
        let mut schema = SchemaDefinition::new("bare");
        schema.id = Some("https://example.org/bare".to_string());
        let class = ClassDefinition::new("Thing");
        assert_eq!(
            class_iri_string("Thing", &class, &schema),
            "https://example.org/bare#Thing"
        );
    }

    #[test]
    fn a_cross_graph_reference_emits_as_an_iri_object_not_a_literal() {
        // The whole point of a cross-graph edge is that another graph can
        // join on it. A literal `"catalog:aws"` joins with nothing.
        let (mut schema, _) = abox_fixture();
        schema.prefixes.insert(
            "catalog".to_string(),
            "https://example.org/catalog/".to_string(),
        );
        let data: serde_norway::Value =
            serde_norway::from_str("bottles:\n  - id: b1\n    stored_in: 'catalog:vault'\n")
                .unwrap();
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");

        use sophia::api::graph::Graph;
        use sophia::api::term::Term;
        use sophia::api::triple::Triple;
        let subject = make_iri("https://example.org/cellar/b1").unwrap();
        let predicate = make_iri("https://example.org/cellar/stored_in").unwrap();
        let objects: Vec<String> = graph
            .triples_matching([subject], [predicate], sophia::api::term::matcher::Any)
            .map(|t| {
                let t = t.unwrap();
                assert!(
                    t.o().is_iri(),
                    "a cross-graph target must be an IRI object, not a literal"
                );
                t.o().iri().expect("iri").to_string()
            })
            .collect();
        assert_eq!(
            objects,
            vec!["https://example.org/catalog/vault".to_string()],
            "and the CURIE expands against the prefix the schema declares"
        );
    }

    #[test]
    fn integer_value_under_a_float_range_emits_xsd_float() {
        let (schema, set) = abox_fixture();
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        // The authored `score: 4` parses as an integer, but the slot's
        // declared range is float — the literal carries the datatype the
        // schema's own SHACL shapes constrain it to (`sh:datatype
        // xsd:float`), never the value's parse kind. SPARQL numeric
        // promotion still joins xsd:float against other numeric types.
        assert_eq!(
            literal_parts(
                &graph,
                "https://example.org/cellar/b1",
                "https://example.org/cellar/score"
            ),
            vec![(
                "4".to_string(),
                "http://www.w3.org/2001/XMLSchema#float".to_string()
            )],
            "a float-range slot's integer value must emit as xsd:float"
        );
    }

    /// Every literal object at (subject IRI, predicate IRI) as its
    /// `(lexical form, datatype IRI)` pair, for asserting A-box typing in
    /// any fixture namespace.
    fn literal_parts(graph: &FastGraph, subject: &str, predicate: &str) -> Vec<(String, String)> {
        use sophia::api::graph::Graph;
        use sophia::api::term::Term;
        use sophia::api::triple::Triple;
        let subject = make_iri(subject).unwrap();
        let predicate = make_iri(predicate).unwrap();
        graph
            .triples_matching([subject], [predicate], sophia::api::term::matcher::Any)
            .map(|t| {
                let t = t.unwrap();
                let o = t.o();
                (
                    o.lexical_form().expect("a literal object").to_string(),
                    o.datatype().expect("a literal object").to_string(),
                )
            })
            .collect()
    }

    /// A schema exercising every range-vs-value-kind combination the A-box
    /// typing contract covers, with data authored against it. Record `e1`
    /// conforms throughout (a date under `date`, an integral float under
    /// `integer`, an integer under `decimal`, a float under `float`, an
    /// integer at a rangeless slot); record `e2` carries the values a
    /// primitive range cannot faithfully type (a malformed date, `NaN`
    /// under `decimal`, an f32-overflowing value under `float`) alongside
    /// `e1`'s wrong-kinded integer under `string`.
    fn typed_abox_fixture() -> (SchemaDefinition, crate::instances::InstanceSet) {
        let mut schema = SchemaDefinition::new("cellar");
        schema.id = Some("https://example.org/cellar".to_string());
        schema.default_prefix = Some("cellar".to_string());
        schema.prefixes.insert(
            "cellar".to_string(),
            "https://example.org/cellar/".to_string(),
        );
        let mut container = ClassDefinition::new("Ledger");
        container.tree_root = true;
        let mut events = SlotDefinition::new("events");
        events.range = Some("Event".to_string());
        events.multivalued = Some(true);
        container.attributes.insert("events".to_string(), events);
        schema.classes.insert("Ledger".to_string(), container);

        let mut event = ClassDefinition::new("Event");
        let mut id = SlotDefinition::new("id");
        id.identifier = true;
        event.attributes.insert("id".to_string(), id);
        for (name, range) in [
            ("on", Some("date")),
            ("label", Some("string")),
            ("count", Some("integer")),
            ("weight", Some("decimal")),
            ("ratio", Some("float")),
            ("note", None),
        ] {
            let mut slot = SlotDefinition::new(name);
            slot.range = range.map(str::to_string);
            event.attributes.insert(name.to_string(), slot);
        }
        schema.classes.insert("Event".to_string(), event);

        let data: serde_norway::Value = serde_norway::from_str(
            "events:\n  - id: e1\n    on: 2024-06-01\n    label: 42\n    count: 5.0\n    weight: 4\n    ratio: 2.5\n    note: 7\n  - id: e2\n    on: tomorrow\n    weight: .nan\n    ratio: 1.0e300\n",
        )
        .unwrap();
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        (schema, set)
    }

    /// The IRI `local` takes in the cellar fixtures' namespace.
    fn cellar(local: &str) -> String {
        format!("https://example.org/cellar/{local}")
    }

    #[test]
    fn a_date_ranged_slots_value_carries_the_shapes_datatype() {
        // A YAML date is string-kinded, but the slot's range is `date` and
        // the same run's shapes say `sh:datatype xsd:date` — an xsd:string
        // literal would fail the shapes the schema itself emitted.
        let (schema, set) = typed_abox_fixture();
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        assert_eq!(
            literal_parts(&graph, &cellar("e1"), &cellar("on")),
            vec![(
                "2024-06-01".to_string(),
                "http://www.w3.org/2001/XMLSchema#date".to_string()
            )],
            "a conforming value is typed by the slot's range, not its parse kind"
        );
    }

    #[test]
    fn a_wrong_kinded_value_emits_as_authored_for_the_shapes_to_reject() {
        // `label: 42` at a string range is a conformance violation. The
        // triple still emits, in the value's own kind — the shapes'
        // `sh:datatype xsd:string` then reports it, nothing vanishes from
        // the output, and a required slot's `sh:minCount` stays satisfied.
        let (schema, set) = typed_abox_fixture();
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        assert_eq!(
            literal_parts(&graph, &cellar("e1"), &cellar("label")),
            vec![(
                "42".to_string(),
                "http://www.w3.org/2001/XMLSchema#integer".to_string()
            )],
            "a nonconforming value stays present, typed as authored, for the shapes to flag"
        );
    }

    #[test]
    fn a_malformed_date_emits_as_a_well_formed_string_for_the_shapes_to_reject() {
        // `on: tomorrow` is string-kinded but outside xsd:date's lexical
        // space: stamping the range's datatype would mint an ill-formed
        // literal some stores reject at load. As authored xsd:string it is
        // well-formed RDF that visibly fails the shapes' sh:datatype.
        let (schema, set) = typed_abox_fixture();
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        assert_eq!(
            literal_parts(&graph, &cellar("e2"), &cellar("on")),
            vec![(
                "tomorrow".to_string(),
                "http://www.w3.org/2001/XMLSchema#string".to_string()
            )],
        );
    }

    #[test]
    fn a_non_finite_decimal_value_stays_present_as_its_authored_kind() {
        // xsd:decimal has no lexical form for NaN, and the kind check
        // cannot flag the value (a float is a valid decimal kind) — so
        // dropping the triple would be silent data loss on every path.
        // As authored xsd:double the value is present and the shapes'
        // sh:datatype xsd:decimal reports the mismatch.
        let (schema, set) = typed_abox_fixture();
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        assert_eq!(
            literal_parts(&graph, &cellar("e2"), &cellar("weight")),
            vec![(
                "NaN".to_string(),
                "http://www.w3.org/2001/XMLSchema#double".to_string()
            )],
        );
    }

    #[test]
    fn an_f32_overflowing_float_value_keeps_its_authored_double_typing() {
        // 1e300 fits xsd:double but overflows xsd:float's single-precision
        // value space — a conforming processor would read it back as INF.
        // The authored double typing preserves the value; the shapes'
        // sh:datatype xsd:float reports that the slot can't hold it.
        let (schema, set) = typed_abox_fixture();
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        let parts = literal_parts(&graph, &cellar("e2"), &cellar("ratio"));
        let [(lexical, datatype)] = parts.as_slice() else {
            panic!("the overflowing value must still emit exactly one literal; got: {parts:?}");
        };
        assert_eq!(datatype, "http://www.w3.org/2001/XMLSchema#double");
        assert_eq!(
            lexical.parse::<f64>().expect("a numeric lexical"),
            1e300,
            "the value survives, exactly"
        );
    }

    #[test]
    fn a_conforming_float_emits_the_shapes_xsd_float() {
        let (schema, set) = typed_abox_fixture();
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        assert_eq!(
            literal_parts(&graph, &cellar("e1"), &cellar("ratio")),
            vec![(
                "2.5".to_string(),
                "http://www.w3.org/2001/XMLSchema#float".to_string()
            )],
        );
    }

    #[test]
    fn an_integral_float_under_an_integer_range_emits_canonical_xsd_integer() {
        // `count: 5.0` conforms to `integer` under number semantics, but
        // `"5.0"^^xsd:integer` is an ill-formed literal — the lexical form
        // must be canonical for the emitted datatype.
        let (schema, set) = typed_abox_fixture();
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        assert_eq!(
            literal_parts(&graph, &cellar("e1"), &cellar("count")),
            vec![(
                "5".to_string(),
                "http://www.w3.org/2001/XMLSchema#integer".to_string()
            )],
            "the integral float takes integer's lexical space"
        );
    }

    #[test]
    fn a_decimal_ranged_integer_emits_xsd_decimal() {
        // The shapes for a decimal range say `sh:datatype xsd:decimal`;
        // collapsing to xsd:double contradicts them.
        let (schema, set) = typed_abox_fixture();
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        assert_eq!(
            literal_parts(&graph, &cellar("e1"), &cellar("weight")),
            vec![(
                "4".to_string(),
                "http://www.w3.org/2001/XMLSchema#decimal".to_string()
            )],
        );
    }

    #[test]
    fn a_rangeless_slots_value_keeps_its_value_kind_typing() {
        // With no range and no `default_range` there is no shape constraint
        // to agree with, so the value's own kind is the only typing there
        // is: the fallback neither vanishes nor fabricates a datatype.
        let (schema, set) = typed_abox_fixture();
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        assert_eq!(
            literal_parts(&graph, &cellar("e1"), &cellar("note")),
            vec![(
                "7".to_string(),
                "http://www.w3.org/2001/XMLSchema#integer".to_string()
            )],
        );
    }

    #[test]
    fn an_enum_named_like_a_primitive_never_takes_the_datatype_path() {
        // The shapes writer checks enum ranges before datatypes, so an enum
        // named `date` gets `sh:in` over value IRIs and no `sh:datatype`.
        // The A-box takes the same branch order: a non-permitted value
        // emits as the authored string, never as an ill-formed xsd:date.
        let mut schema = SchemaDefinition::new("cellar");
        schema.id = Some("https://example.org/cellar".to_string());
        schema.default_prefix = Some("cellar".to_string());
        schema.prefixes.insert(
            "cellar".to_string(),
            "https://example.org/cellar/".to_string(),
        );
        let mut phases = crate::linkml::EnumDefinition::new("date");
        phases.permissible_values.insert(
            "start".to_string(),
            crate::linkml::PermissibleValue::new("start"),
        );
        schema.enums.insert("date".to_string(), phases);
        let mut container = ClassDefinition::new("Ledger");
        container.tree_root = true;
        let mut events = SlotDefinition::new("events");
        events.range = Some("Event".to_string());
        events.multivalued = Some(true);
        container.attributes.insert("events".to_string(), events);
        schema.classes.insert("Ledger".to_string(), container);
        let mut event = ClassDefinition::new("Event");
        let mut id = SlotDefinition::new("id");
        id.identifier = true;
        event.attributes.insert("id".to_string(), id);
        let mut phase = SlotDefinition::new("phase");
        phase.range = Some("date".to_string());
        event.attributes.insert("phase".to_string(), phase);
        schema.classes.insert("Event".to_string(), event);

        let data: serde_norway::Value =
            serde_norway::from_str("events:\n  - id: e1\n    phase: someday\n").unwrap();
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        assert_eq!(
            literal_parts(&graph, &cellar("e1"), &cellar("phase")),
            vec![(
                "someday".to_string(),
                "http://www.w3.org/2001/XMLSchema#string".to_string()
            )],
            "the enum branch wins the name collision, as it does in the shapes"
        );
    }

    #[test]
    fn abox_literal_datatype_and_sh_datatype_agree_for_the_same_slot() {
        // The contract behind all of the above: the A-box literal's datatype
        // and the shapes' `sh:datatype` for one slot come from the same
        // derivation, so `generate` cannot contradict itself in one run.
        use sophia::api::graph::Graph;
        use sophia::api::triple::Triple;
        let (schema, set) = typed_abox_fixture();
        let abox = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        let shapes = build_shacl_graph(&schema).expect("shapes");
        let sh_path = make_iri("http://www.w3.org/ns/shacl#path").unwrap();
        let on = make_iri(&cellar("on")).unwrap();
        let shape_dt: Vec<String> = shapes
            .triples_matching(sophia::api::term::matcher::Any, [sh_path], [on])
            .filter_map(|t| node_name(t.unwrap().s()))
            .flat_map(|shape| objects_of(&shapes, &shape, "http://www.w3.org/ns/shacl#datatype"))
            .collect();
        let abox_dt: Vec<String> = literal_parts(&abox, &cellar("e1"), &cellar("on"))
            .into_iter()
            .map(|(_, datatype)| datatype)
            .collect();
        assert_eq!(
            shape_dt, abox_dt,
            "the shape's sh:datatype and the emitted literal's datatype must be one value"
        );
    }

    /// A schema whose `qualifies` slot ranges over an `any_of` union of two
    /// classes — the T-box and A-box shapes a union carries.
    fn union_tbox_fixture() -> SchemaDefinition {
        let mut schema = SchemaDefinition::new("prov");
        schema.id = Some("https://example.org/prov".to_string());
        schema.default_prefix = Some("prov".to_string());
        schema
            .prefixes
            .insert("prov".to_string(), "https://example.org/prov/".to_string());
        schema.default_range = Some("string".to_string());

        let mut id = SlotDefinition::new("id");
        id.identifier = true;
        let mut qualifies = SlotDefinition::new("qualifies");
        let mut claim_branch = SlotDefinition::new("");
        claim_branch.range = Some("Claim".to_string());
        let mut method_branch = SlotDefinition::new("");
        method_branch.range = Some("Method".to_string());
        qualifies.any_of = vec![claim_branch, method_branch];

        let mut root = ClassDefinition::new("Root");
        root.tree_root = true;
        for (name, range) in [("states", "State"), ("claims", "Claim")] {
            let mut s = SlotDefinition::new(name);
            s.range = Some(range.to_string());
            s.multivalued = Some(true);
            root.attributes.insert(name.to_string(), s);
        }
        schema.classes.insert("Root".to_string(), root);

        let mut state = ClassDefinition::new("State");
        state.attributes.insert("id".to_string(), id.clone());
        state.attributes.insert("qualifies".to_string(), qualifies);
        schema.classes.insert("State".to_string(), state);

        let mut claim = ClassDefinition::new("Claim");
        claim.attributes.insert("id".to_string(), id.clone());
        schema.classes.insert("Claim".to_string(), claim);

        // Both union members must be declared classes; an undeclared member
        // would make this a mixed union, whose strings stay literals.
        let mut method = ClassDefinition::new("Method");
        method.attributes.insert("id".to_string(), id);
        schema.classes.insert("Method".to_string(), method);

        schema
    }

    /// A node's IRI, or `_:` and its label for a blank node.
    fn node_name(t: impl sophia::api::term::Term) -> Option<String> {
        match t.bnode_id() {
            Some(id) => Some(format!("_:{}", id.as_str())),
            None => t.iri().map(|i| i.as_str().to_string()),
        }
    }

    /// Whether `graph` holds a triple joining these nodes, each named as
    /// [`node_name`] names it.
    fn has_triple(graph: &FastGraph, subject: &str, predicate: &str, object: &str) -> bool {
        use sophia::api::graph::Graph;
        use sophia::api::triple::Triple;
        graph.triples().filter_map(Result::ok).any(|t| {
            node_name(t.s()).is_some_and(|n| n == subject)
                && node_name(t.p()).is_some_and(|n| n == predicate)
                && node_name(t.o()).is_some_and(|n| n == object)
        })
    }

    /// A slot specializing another (slot-level `is_a`) emits
    /// `rdfs:subPropertyOf`, so RDF consumers see the subset relation the
    /// schema states — every value of the child is also a value of the
    /// parent.
    #[test]
    fn a_slot_specializing_another_emits_sub_property_of() {
        let mut schema = SchemaDefinition::new("s");
        schema.id = Some("https://example.org/s".to_string());
        let mut anchors = SlotDefinition::new("expected_anchors");
        anchors.range = Some("string".to_string());
        schema.slots.insert("expected_anchors".to_string(), anchors);
        let mut citations = SlotDefinition::new("expected_citations");
        citations.range = Some("string".to_string());
        citations.is_a = Some("expected_anchors".to_string());
        schema
            .slots
            .insert("expected_citations".to_string(), citations);

        let graph = build_rdf_graph(&schema).expect("build graph");
        assert!(
            has_triple(
                &graph,
                "https://example.org/s#expected_citations",
                "http://www.w3.org/2000/01/rdf-schema#subPropertyOf",
                "https://example.org/s#expected_anchors",
            ),
            "the specializing slot must state rdfs:subPropertyOf its parent"
        );
    }

    /// A parent declared as a class attribute resolves to the IRI that
    /// attribute's own emission uses — its `slot_uri` — never a minted
    /// fallback, so the `rdfs:subPropertyOf` edge lands on a property the
    /// graph actually declares.
    #[test]
    fn a_specialization_of_an_attribute_parent_targets_its_declared_iri() {
        let mut schema = SchemaDefinition::new("s");
        schema.id = Some("https://example.org/s".to_string());
        let mut item = ClassDefinition::new("Item");
        let mut parent = SlotDefinition::new("relation");
        parent.slot_uri = Some("http://purl.org/dc/terms/relation".to_string());
        item.attributes.insert("relation".to_string(), parent);
        schema.classes.insert("Item".to_string(), item);
        let mut child = SlotDefinition::new("cites");
        child.is_a = Some("relation".to_string());
        schema.slots.insert("cites".to_string(), child);

        let graph = build_rdf_graph(&schema).expect("build graph");
        assert!(
            has_triple(
                &graph,
                "https://example.org/s#cites",
                "http://www.w3.org/2000/01/rdf-schema#subPropertyOf",
                "http://purl.org/dc/terms/relation",
            ),
            "the parent IRI must be the attribute's declared slot_uri"
        );
    }

    /// The `owl:versionIRI` joins the schema `id` and version with exactly
    /// one slash, whichever way the `id` is spelled — an empty path segment
    /// is significant in a URI, so `…/wine//0.2.0` and `…/wine/0.2.0` are
    /// different resources and anything resolving or joining on the version
    /// IRI would miss.
    #[test]
    fn version_iri_joins_with_a_single_slash_whatever_the_id_spelling() {
        let version_iri_for = |id: &str| {
            let mut schema = SchemaDefinition::new("wine");
            schema.id = Some(id.to_string());
            schema.version = Some("0.2.0".to_string());
            let graph = build_rdf_graph(&schema).expect("build graph");
            objects_of(&graph, id, "http://www.w3.org/2002/07/owl#versionIRI")
        };
        assert_eq!(
            version_iri_for("https://example.org/wine/"),
            vec!["https://example.org/wine/0.2.0".to_string()],
            "a slash-ended id must not yield a doubled slash"
        );
        assert_eq!(
            version_iri_for("https://example.org/wine"),
            vec!["https://example.org/wine/0.2.0".to_string()],
            "a bare id gains the one separator"
        );
    }

    /// A top-level slot typed only by `default_range` still emits its
    /// `rdfs:range`: loading materializes the default into the slot
    /// definition, and the writer emits what the definition carries —
    /// whichever path (top-level `slots:` or class attributes) a property
    /// arrives by.
    #[test]
    fn a_default_ranged_top_level_slot_emits_its_range() {
        let mut schema = SchemaDefinition::new("s");
        schema.id = Some("https://example.org/s".to_string());
        schema.default_range = Some("string".to_string());
        schema
            .slots
            .insert("question".to_string(), SlotDefinition::new("question"));
        let mut item = ClassDefinition::new("Item");
        item.slots.push("question".to_string());
        schema.classes.insert("Item".to_string(), item);
        crate::linkml_resolve::materialize_default_range(&mut schema);

        let graph = build_rdf_graph(&schema).expect("build graph");
        let ranges = objects_of(
            &graph,
            "https://example.org/s#question",
            "http://www.w3.org/2000/01/rdf-schema#range",
        );
        assert_eq!(
            ranges,
            vec!["http://www.w3.org/2001/XMLSchema#string".to_string()],
            "the defaulted slot should carry xsd:string"
        );
    }

    /// The object nodes of every `subject predicate ?o` triple, named as
    /// [`node_name`] names them.
    fn objects_of(graph: &FastGraph, subject: &str, predicate: &str) -> Vec<String> {
        use sophia::api::graph::Graph;
        use sophia::api::triple::Triple;
        graph
            .triples()
            .filter_map(Result::ok)
            .filter(|t| {
                node_name(t.s()).is_some_and(|n| n == subject)
                    && node_name(t.p()).is_some_and(|n| n == predicate)
            })
            .filter_map(|t| node_name(t.o()))
            .collect()
    }

    /// A schema with one enum and a slot ranged on it.
    fn enum_fixture() -> SchemaDefinition {
        use crate::linkml::{EnumDefinition, PermissibleValue};
        let mut schema = SchemaDefinition::new("orders");
        schema.id = Some("https://example.org/orders".to_string());
        schema.default_prefix = Some("orders".to_string());
        schema.prefixes.insert(
            "orders".to_string(),
            "https://example.org/orders/".to_string(),
        );
        let mut status = EnumDefinition::new("OrderStatus");
        status.description = Some("How far along an order is".to_string());
        for (key, desc) in [("open", "Not yet shipped"), ("shipped", "On its way")] {
            let mut pv = PermissibleValue::new(key);
            pv.description = Some(desc.to_string());
            status.permissible_values.insert(key.to_string(), pv);
        }
        // A value whose display text differs from its map key, so the two
        // ways of naming a permissible value are distinguishable.
        let mut on_hold = PermissibleValue::new("On hold");
        on_hold.description = Some("Paused by the customer".to_string());
        status
            .permissible_values
            .insert("on_hold".to_string(), on_hold);
        schema.enums.insert("OrderStatus".to_string(), status);

        let mut order = ClassDefinition::new("Order");
        let mut id = SlotDefinition::new("id");
        id.identifier = true;
        order.attributes.insert("id".to_string(), id);
        let mut slot = SlotDefinition::new("status");
        slot.range = Some("OrderStatus".to_string());
        order.attributes.insert("status".to_string(), slot);
        schema.classes.insert("Order".to_string(), order);

        let mut root = ClassDefinition::new("Book");
        root.tree_root = true;
        let mut orders = SlotDefinition::new("orders");
        orders.range = Some("Order".to_string());
        orders.multivalued = Some(true);
        root.attributes.insert("orders".to_string(), orders);
        schema.classes.insert("Book".to_string(), root);
        schema
    }

    #[test]
    fn an_enum_becomes_a_class_whose_permissible_values_are_individuals() {
        // Enums were absent from RDF entirely: a consumer loading the
        // ontology could not see what values a status may take.
        let graph = build_rdf_graph(&enum_fixture()).expect("graph");
        let enum_iri = "https://example.org/orders/OrderStatus";
        let rdf_type = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
        assert!(
            has_triple(
                &graph,
                enum_iri,
                rdf_type,
                "http://www.w3.org/2002/07/owl#Class"
            ),
            "the enum is a class"
        );
        for value in ["open", "shipped"] {
            let value_iri = format!("https://example.org/orders/OrderStatus#{value}");
            assert!(
                has_triple(
                    &graph,
                    &value_iri,
                    rdf_type,
                    "http://www.w3.org/2002/07/owl#NamedIndividual"
                ) && has_triple(&graph, &value_iri, rdf_type, enum_iri),
                "`{value}` is a named individual of the enum"
            );
        }
        let one_of = objects_of(&graph, enum_iri, "http://www.w3.org/2002/07/owl#oneOf");
        assert_eq!(
            one_of.len(),
            1,
            "the enum enumerates its values; got: {one_of:?}"
        );
    }

    #[test]
    fn an_enum_ranged_slot_declares_an_object_property() {
        // The enum is a class whose values are individuals, so a slot ranged
        // on it relates individuals — a datatype property with a class range
        // is a contradiction.
        let graph = build_rdf_graph(&enum_fixture()).expect("graph");
        let status = "https://example.org/orders/status";
        let rdf_type = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
        assert!(
            has_triple(
                &graph,
                status,
                rdf_type,
                "http://www.w3.org/2002/07/owl#ObjectProperty"
            ),
            "an enum-ranged slot is an object property"
        );
        assert!(
            !has_triple(
                &graph,
                status,
                rdf_type,
                "http://www.w3.org/2002/07/owl#DatatypeProperty"
            ),
            "and not also a datatype property"
        );
    }

    #[test]
    fn an_individuals_enum_value_asserts_the_value_individual() {
        // The A-box must point at the enum value's individual, not repeat the
        // value as a literal — otherwise it contradicts the object property.
        let schema = enum_fixture();
        let data: serde_norway::Value =
            serde_norway::from_str("orders:\n  - {id: o1, status: shipped}\n").unwrap();
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        assert!(
            has_triple(
                &graph,
                "https://example.org/orders/o1",
                "https://example.org/orders/status",
                "https://example.org/orders/OrderStatus#shipped"
            ),
            "the assertion names the value's individual"
        );
        use sophia::api::graph::Graph;
        use sophia::api::term::Term;
        use sophia::api::triple::Triple;
        let literal_kept = graph.triples().filter_map(Result::ok).any(|t| {
            t.p()
                .iri()
                .is_some_and(|i| i.as_str() == "https://example.org/orders/status")
                && t.o().lexical_form().is_some_and(|l| l == "shipped")
        });
        assert!(!literal_kept, "and does not also assert the bare literal");
    }

    #[test]
    fn an_enum_value_resolves_by_either_its_key_or_its_text() {
        // A permissible value can be named in data by its map key or by its
        // display text; both must reach the same individual.
        let schema = enum_fixture();
        for authored in ["on_hold", "On hold"] {
            let data: serde_norway::Value =
                serde_norway::from_str(&format!("orders:\n  - {{id: o1, status: {authored}}}\n"))
                    .unwrap();
            let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
            let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
            assert!(
                has_triple(
                    &graph,
                    "https://example.org/orders/o1",
                    "https://example.org/orders/status",
                    "https://example.org/orders/OrderStatus#on_hold"
                ),
                "`{authored}` must resolve to the value's individual"
            );
        }
    }

    /// gen-owl makes the slot an object property whether or not its enum
    /// lists values (`conformance/probe_open_enum.py`), so a value is an IRI.
    #[test]
    fn a_value_of_an_enum_that_lists_none_is_named_under_the_enum() {
        let mut schema = enum_fixture();
        let status = schema.enums.get_mut("OrderStatus").expect("the enum");
        status.permissible_values.clear();
        let object_of = |authored: &str| {
            use sophia::api::graph::Graph;
            use sophia::api::term::Term;
            use sophia::api::triple::Triple;
            let data: serde_norway::Value =
                serde_norway::from_str(&format!("orders:\n  - {{id: o1, status: {authored}}}\n"))
                    .unwrap();
            let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
            let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
            let stated = graph
                .triples()
                .filter_map(Result::ok)
                .find(|t| {
                    t.s()
                        .iri()
                        .is_some_and(|i| i.as_str() == "https://example.org/orders/o1")
                        && t.p()
                            .iri()
                            .is_some_and(|i| i.as_str() == "https://example.org/orders/status")
                })
                .expect("the record states it");
            let object = stated.o();
            object
                .iri()
                .map(|iri| iri.to_string())
                .ok_or_else(|| object.lexical_form().map(|text| text.to_string()))
        };

        assert_eq!(
            object_of("any thing"),
            Ok("https://example.org/orders/OrderStatus#any%20thing".to_string())
        );
        assert_eq!(
            object_of("3"),
            Err(Some("3".to_string())),
            "a number is no value of an enum, so it stays as written"
        );
    }

    const SHELF: &str = "https://example.org/shelf/";

    /// An enum, a union of classes, and two rules with `any_of`
    /// alternatives, each written with nodes of their own. `reversed`
    /// declares the rules in the opposite order; the model keeps classes,
    /// slots, and enum values in name order whatever order they are
    /// declared in.
    fn structure_fixture(values: &[&str], reversed: bool) -> SchemaDefinition {
        let slots = [
            "id: {identifier: true}",
            "status: {range: Status}",
            "size: {any_of: [{range: integer}, {range: float}]}",
            "kind: {}",
            "holds: {any_of: [{range: Box}, {range: Crate}]}",
        ];
        let carried = ["id", "status", "size", "kind", "holds"];
        let mut rules = [
            "      - preconditions: {slot_conditions: {kind: {equals_string: big}}}\n        \
             postconditions:\n          any_of:\n            - slot_conditions: {size: \
             {minimum_value: 10}}\n            - slot_conditions: {holds: {required: true}}\n",
            "      - preconditions: {slot_conditions: {kind: {equals_string: small}}}\n        \
             postconditions: {slot_conditions: {size: {any_of: [{maximum_value: 3}, \
             {equals_number: 7}]}}}\n",
        ];
        if reversed {
            rules.reverse();
        }
        let values: String = values
            .iter()
            .map(|v| format!("      {v}: {{}}\n"))
            .collect();
        let yaml = format!(
            "id: https://example.org/shelf\nname: shelf\nprefixes:\n  shelf: {SHELF}\n\
             default_prefix: shelf\ndefault_range: string\nenums:\n  Status:\n    \
             permissible_values:\n{values}classes:\n  Shelf:\n    tree_root: true\n    \
             slots: [{}]\n    rules:\n{}  Box: {{slots: [id]}}\n  Crate: {{slots: [id]}}\n\
             slots:\n{}",
            carried.join(", "),
            rules.concat(),
            slots.iter().map(|s| format!("  {s}\n")).collect::<String>(),
        );
        serde_norway::from_str(&yaml).expect("fixture schema")
    }

    /// What each schema-only output writes for `schema`: the OWL graph in
    /// all four syntaxes, then the SHACL shapes. Each comes with its text
    /// and an independent store loaded from it.
    fn schema_outputs(
        schema: &SchemaDefinition,
    ) -> Vec<(&'static str, String, oxigraph::store::Store)> {
        let mut outputs =
            each_rdf_serialization(schema, &crate::instances::InstanceSet::default(), None);
        let content = shapes_turtle(schema);
        let store = oracle::load(oxigraph::io::RdfFormat::Turtle, &content);
        outputs.push(("shapes.ttl", content, store));
        outputs
    }

    /// The SHACL shapes `ShaclWriter` writes for `schema`, as Turtle.
    fn shapes_turtle(schema: &SchemaDefinition) -> String {
        let temp_dir = TempDir::new().expect("temp dir");
        let path = temp_dir.path().join("shapes.ttl");
        crate::shacl_writer::ShaclWriter::new()
            .write(schema, &path)
            .expect("write shapes");
        fs::read_to_string(&path).expect("read shapes")
    }

    /// A registered namespace answers only for the schema's terms, so no
    /// structural node is named in it.
    #[test]
    fn only_the_schemas_own_terms_are_named_in_its_namespace() {
        let terms = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let owl = terms(&[
            "Box",
            "Crate",
            "Shelf",
            "Status",
            "Status#done",
            "Status#planned",
            "holds",
            "id",
            "kind",
            "size",
            "status",
        ]);
        let shacl = terms(&[
            "Box",
            "Crate",
            "Shelf",
            "Status#done",
            "Status#planned",
            "holds",
            "id",
            "kind",
            "size",
            "status",
        ]);
        for (name, content, store) in
            schema_outputs(&structure_fixture(&["done", "planned"], false))
        {
            let expected = if name == "shapes.ttl" { &shacl } else { &owl };
            assert_eq!(
                &oracle::named_in(&store, SHELF),
                expected,
                "{name} names only the schema's terms; got:\n{content}"
            );
            let rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
            let sh = "http://www.w3.org/ns/shacl#";
            let structural = format!(
                "ASK {{ {{ ?node <{rdf}first> ?member }} UNION {{ ?cell <{rdf}rest> ?node }} \
                 UNION {{ ?subject <{sh}property> ?node }} UNION {{ ?subject <{sh}not> ?node }} \
                 UNION {{ ?node <http://www.w3.org/2002/07/owl#unionOf> ?list }} \
                 FILTER(!isBlank(?node) && ?node != <{rdf}nil>) }}"
            );
            assert!(
                !oracle::ask(&store, &structural),
                "{name}: every list cell, property shape, condition, and union is a blank \
                 node; got:\n{content}"
            );
        }
    }

    /// Lists and shapes held by blank nodes are reached from the node shape
    /// or property they belong to, with every member in order.
    #[test]
    fn lists_and_shapes_are_reached_from_their_owner_in_order() {
        const OWL: &str = "http://www.w3.org/2002/07/owl#";
        const SH: &str = "http://www.w3.org/ns/shacl#";
        let outputs = schema_outputs(&structure_fixture(&["done", "planned"], false));
        let (shacl, owl): (Vec<_>, Vec<_>) = outputs
            .iter()
            .partition(|(name, _, _)| *name == "shapes.ttl");
        for (name, content, store) in owl {
            for (claim, query) in [
                (
                    "the enum lists its values in order",
                    format!(
                        "ASK {{ <{SHELF}Status> <{OWL}oneOf> \
                         ( <{SHELF}Status#done> <{SHELF}Status#planned> ) }}"
                    ),
                ),
                (
                    "the union of classes ranges over both members",
                    format!(
                        "ASK {{ <{SHELF}holds> <http://www.w3.org/2000/01/rdf-schema#range> \
                         [ a <{OWL}Class> ; <{OWL}unionOf> ( <{SHELF}Box> <{SHELF}Crate> ) ] }}"
                    ),
                ),
            ] {
                assert!(
                    oracle::ask(store, &query),
                    "{name}: {claim}; got:\n{content}"
                );
            }
        }
        let [(_, content, shapes)] = shacl[..] else {
            panic!("one shapes output");
        };
        for (claim, query) in [
            (
                "the enum-ranged property closes its values with sh:in",
                format!(
                    "ASK {{ <{SHELF}Shelf> <{SH}property> [ <{SH}path> <{SHELF}status> ; \
                     <{SH}in> ( <{SHELF}Status#done> <{SHELF}Status#planned> ) ] }}"
                ),
            ),
            (
                "a rule is sh:or ( [ sh:not pre ] post ), with post's alternatives",
                format!(
                    "ASK {{ <{SHELF}Shelf> <{SH}or> ( [ <{SH}not> ?pre ] ?post ) . \
                     ?pre <{SH}property> [ <{SH}path> <{SHELF}kind> ; <{SH}hasValue> \"big\" ] . \
                     ?post <{SH}or> ( [ <{SH}property> [ <{SH}path> <{SHELF}size> ; \
                     <{SH}minInclusive> ?min ] ] [ <{SH}property> [ <{SH}path> <{SHELF}holds> ; \
                     <{SH}minCount> 1 ] ] ) . FILTER(?min = 10) }}"
                ),
            ),
            (
                "a condition's any_of is an sh:or of member shapes on its property shape",
                format!(
                    "ASK {{ <{SHELF}Shelf> <{SH}or> ( [ <{SH}not> ?pre ] ?post ) . \
                     ?pre <{SH}property> [ <{SH}path> <{SHELF}kind> ; <{SH}hasValue> \"small\" ] . \
                     ?post <{SH}property> [ <{SH}path> <{SHELF}size> ; <{SH}or> \
                     ( [ <{SH}maxInclusive> ?max ] [ <{SH}hasValue> ?seven ] ) ] . \
                     FILTER(?max = 3 && ?seven = 7) }}"
                ),
            ),
        ] {
            assert!(
                oracle::ask(shapes, &query),
                "shapes: {claim}; got:\n{content}"
            );
        }
    }

    /// Blank-node labels come from the graph, not from the order the schema
    /// declares things in or from the run.
    #[test]
    fn structural_blank_nodes_repeat_byte_for_byte() {
        let texts = |reversed: bool| -> Vec<(&'static str, String)> {
            schema_outputs(&structure_fixture(&["done", "planned"], reversed))
                .into_iter()
                .map(|(name, content, _)| (name, content))
                .collect()
        };
        let first = texts(false);
        for (again, how) in [
            (texts(false), "a rerun"),
            (texts(true), "rules declared in another order"),
        ] {
            // sophia's JSON-LD writer orders each node's keys differently
            // from run to run, whatever the labels; the graph it writes is
            // still the same, which the other tests read.
            for ((name, before), (_, after)) in first
                .iter()
                .zip(&again)
                .filter(|((name, _), _)| *name != "out.jsonld")
            {
                assert_eq!(before, after, "{name}: {how} writes the same bytes");
            }
        }
    }

    /// The blank-node labels in `nt`, one N-Triples document.
    fn blank_labels(nt: &str) -> std::collections::BTreeSet<&str> {
        nt.split_whitespace()
            .filter(|token| token.starts_with("_:"))
            .collect()
    }

    /// A blank node's label follows from where it hangs and what it holds,
    /// so a change elsewhere in the schema, such as its version, leaves the
    /// label where it was.
    #[test]
    fn an_unrelated_edit_moves_no_blank_node_label() {
        let nt = |schema: &SchemaDefinition| -> String {
            let temp_dir = TempDir::new().expect("temp dir");
            let path = temp_dir.path().join("out.nt");
            NTriplesWriter::new().write(schema, &path).expect("write");
            fs::read_to_string(&path).expect("read")
        };
        let before = structure_fixture(&["done", "planned"], false);
        let mut after = before.clone();
        after.version = Some("2.0.0".to_string());
        let (before, after) = (nt(&before), nt(&after));
        assert!(
            !blank_labels(&before).is_empty(),
            "the fixture writes blank nodes"
        );
        assert_eq!(
            blank_labels(&before),
            blank_labels(&after),
            "a version bump keeps every blank-node label"
        );
    }

    /// The labeling reads blank nodes as trees hanging from IRIs, so a blank
    /// node shared by two parents, hanging from none, or in a cycle no IRI
    /// is above, is refused rather than given a label that would not tell
    /// it apart.
    #[test]
    fn a_blank_node_that_is_not_hung_from_one_parent_is_refused() {
        let iri = |local: &str| iri_term(&format!("https://example.org/t/{local}")).unwrap();
        let shared = blank_term("shared".to_string());
        let mut two_parents = FastGraph::new();
        triple(&mut two_parents, iri("a"), iri("p"), &shared).unwrap();
        triple(&mut two_parents, iri("b"), iri("p"), &shared).unwrap();
        let mut no_parent = FastGraph::new();
        triple(&mut no_parent, &shared, iri("p"), iri("a")).unwrap();
        let mut one_parent = FastGraph::new();
        triple(&mut one_parent, iri("a"), iri("p"), &shared).unwrap();
        triple(&mut one_parent, &shared, iri("q"), iri("b")).unwrap();
        for (graph, parents) in [(&two_parents, "2"), (&no_parent, "0")] {
            let err = label_blank_nodes(graph).expect_err("refused").to_string();
            assert!(
                err.contains(&format!("hangs from {parents} parents")),
                "the refusal says how many parents: {err}"
            );
        }
        let mut cycle = one_parent.clone();
        let (left, right) = (
            blank_term("left".to_string()),
            blank_term("right".to_string()),
        );
        triple(&mut cycle, &left, iri("p"), &right).unwrap();
        triple(&mut cycle, &right, iri("p"), &left).unwrap();
        let err = label_blank_nodes(&cycle).expect_err("refused").to_string();
        assert!(
            (err.contains("`left`") || err.contains("`right`"))
                && err.contains("hangs from no IRI"),
            "the refusal names a node of the cycle: {err}"
        );
        assert!(
            label_blank_nodes(&one_parent).is_ok(),
            "a blank node with one parent is labeled"
        );
    }

    /// Two classes sharing a long enum each hold an `sh:in` list over the
    /// same values, the shape a general canonicalization recurses on once
    /// per cell; labeling them is linear and needs no deep stack.
    #[test]
    fn a_long_enum_on_two_classes_writes_its_shapes() {
        let values: String = (0..5_000).map(|i| format!("      v{i}: {{}}\n")).collect();
        let yaml = format!(
            "id: https://example.org/long\nname: long\nprefixes:\n  long: https://example.org/long/\n\
             default_prefix: long\ndefault_range: string\nenums:\n  Code:\n    \
             permissible_values:\n{values}classes:\n  Base:\n    slots: [code]\n  \
             Derived:\n    is_a: Base\nslots:\n  code: {{range: Code}}\n"
        );
        let schema: SchemaDefinition = serde_norway::from_str(&yaml).expect("fixture schema");
        let shapes = build_shacl_graph(&schema).expect("shapes");
        let sh_in = make_iri("http://www.w3.org/ns/shacl#in").unwrap();
        assert_eq!(
            shapes
                .triples_matching(
                    sophia::api::term::matcher::Any,
                    [sh_in],
                    sophia::api::term::matcher::Any
                )
                .count(),
            2,
            "each class's property shape closes the enum with its own sh:in"
        );
    }

    /// Concatenated N-Triples merge blank nodes that share a label, so two
    /// schemas' structural nodes share a label only when they are the same
    /// structure.
    #[test]
    fn concatenated_schemas_keep_their_structural_nodes_apart() {
        let nt = |values: &[&str]| -> String {
            let temp_dir = TempDir::new().expect("temp dir");
            let path = temp_dir.path().join("out.nt");
            NTriplesWriter::new()
                .write(&structure_fixture(values, false), &path)
                .expect("write");
            fs::read_to_string(&path).expect("read")
        };
        let two = [nt(&["done", "planned"]), nt(&["done", "lost", "planned"])].concat();
        let store = oracle::load(oxigraph::io::RdfFormat::NTriples, &two);
        let rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
        assert!(
            !oracle::ask(
                &store,
                &format!(
                    "ASK {{ ?cell ?p ?a, ?b \
                     FILTER(?p IN (<{rdf}first>, <{rdf}rest>) && ?a != ?b) }}"
                )
            ),
            "no list cell of one schema is a cell of the other; got:\n{two}"
        );
        let one = nt(&["done", "planned"]);
        let same = [nt(&["done", "planned"]), nt(&["done", "planned"])].concat();
        assert_eq!(
            oracle::load(oxigraph::io::RdfFormat::NTriples, &same)
                .len()
                .expect("len"),
            oracle::load(oxigraph::io::RdfFormat::NTriples, &one)
                .len()
                .expect("len"),
            "two copies of one schema are one graph"
        );
    }

    #[test]
    fn an_enum_ranged_slot_ranges_over_the_enum_class() {
        let graph = build_rdf_graph(&enum_fixture()).expect("graph");
        assert!(
            has_triple(
                &graph,
                "https://example.org/orders/status",
                "http://www.w3.org/2000/01/rdf-schema#range",
                "https://example.org/orders/OrderStatus"
            ),
            "an enum-ranged slot ranges over the enum's class"
        );
    }

    #[test]
    fn a_union_of_classes_declares_an_object_property() {
        // The A-box asserts IRI objects for this slot, so the T-box must
        // declare it an object property — a datatype declaration alongside
        // IRI objects is a contradiction an OWL reasoner will reject.
        let graph = build_rdf_graph(&union_tbox_fixture()).expect("graph");
        let qualifies = "https://example.org/prov/qualifies";
        assert!(
            has_triple(
                &graph,
                qualifies,
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                "http://www.w3.org/2002/07/owl#ObjectProperty"
            ),
            "a union of classes is an object property"
        );
        assert!(
            !has_triple(
                &graph,
                qualifies,
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                "http://www.w3.org/2002/07/owl#DatatypeProperty"
            ),
            "and must not also be declared a datatype property"
        );
    }

    #[test]
    fn a_union_of_classes_ranges_over_an_owl_union() {
        // `rdfs:range` names a class expression whose `owl:unionOf` list
        // holds every member, so a consumer can see what the slot accepts.
        let graph = build_rdf_graph(&union_tbox_fixture()).expect("graph");
        let ranges = objects_of(
            &graph,
            "https://example.org/prov/qualifies",
            "http://www.w3.org/2000/01/rdf-schema#range",
        );
        assert_eq!(
            ranges.len(),
            1,
            "one range, a union expression; got: {ranges:?}"
        );
        let union_node = &ranges[0];
        assert!(
            has_triple(
                &graph,
                union_node,
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                "http://www.w3.org/2002/07/owl#Class"
            ),
            "the range is a class expression"
        );
        let list_head = objects_of(&graph, union_node, "http://www.w3.org/2002/07/owl#unionOf");
        assert_eq!(list_head.len(), 1, "one union list; got: {list_head:?}");

        // Walk the RDF list and collect its members.
        let mut members = Vec::new();
        let mut cell = list_head[0].clone();
        let nil = "http://www.w3.org/1999/02/22-rdf-syntax-ns#nil";
        // Bounded so a malformed list fails the assertion rather than hanging.
        for _ in 0..8 {
            if cell == nil {
                break;
            }
            members.extend(objects_of(
                &graph,
                &cell,
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#first",
            ));
            let rest = objects_of(
                &graph,
                &cell,
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest",
            );
            assert_eq!(rest.len(), 1, "a well-formed list cell has one rest");
            cell = rest[0].clone();
        }
        assert_eq!(cell, nil, "the list terminates");
        members.sort();
        assert_eq!(
            members,
            vec![
                "https://example.org/prov/Claim".to_string(),
                "https://example.org/prov/Method".to_string()
            ],
            "the union lists both member classes"
        );
    }

    #[test]
    fn a_union_ranged_slot_emits_an_object_property_assertion() {
        // A slot whose range is an `any_of` class union carries references,
        // not literals — so the A-box must contain an object-property
        // assertion between the two individuals, not a string.
        let schema = union_tbox_fixture();
        let data: serde_norway::Value =
            serde_norway::from_str("states:\n  - {id: s1, qualifies: c1}\nclaims:\n  - {id: c1}\n")
                .unwrap();
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");

        use sophia::api::graph::Graph;
        use sophia::api::triple::Triple;
        let subject = make_iri("https://example.org/prov/s1").unwrap();
        let predicate = make_iri("https://example.org/prov/qualifies").unwrap();
        let linked = graph
            .triples_matching([subject], [predicate], sophia::api::term::matcher::Any)
            .filter_map(Result::ok)
            .any(|t| {
                use sophia::api::term::Term;
                t.o()
                    .iri()
                    .is_some_and(|i| i.to_string().contains("prov/c1"))
            });
        assert!(
            linked,
            "a union-ranged slot must assert an object property to the referenced individual"
        );
    }

    #[test]
    fn a_slot_the_class_does_not_declare_asserts_at_linkmls_default_slot_iri() {
        let (schema, _) = abox_fixture();
        let data: serde_norway::Value = serde_norway::from_str(
            "bottles:\n  - id: b1\n    tasting note: smoky\n    vintage: '2019'\n",
        )
        .unwrap();
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        let graph = build_rdf_graph_with_instances(&schema, Some(&set)).expect("graph");
        for (predicate, value) in [("tasting_note", "smoky"), ("vintage", "2019")] {
            let lexical_forms: Vec<String> =
                literal_parts(&graph, &cellar("b1"), &cellar(predicate))
                    .into_iter()
                    .map(|(lexical, _)| lexical)
                    .collect();
            assert_eq!(lexical_forms, vec![value], "b1's value under {predicate}");
        }
    }

    #[test]
    fn each_rdf_writer_with_instances_carries_the_abox() {
        // The three non-Turtle writers must route the attached A-box into
        // their output (Turtle's is covered by the oxigraph oracle).
        let (schema, set) = abox_fixture();
        let temp_dir = TempDir::new().expect("temp dir");
        let writers: [(Box<dyn Writer>, &str); 3] = [
            (
                Box::new(JsonLdWriter::new().with_instances(set.clone())),
                "out.jsonld",
            ),
            (
                Box::new(RdfXmlWriter::new().with_instances(set.clone())),
                "out.rdf",
            ),
            (
                Box::new(NTriplesWriter::new().with_instances(set.clone())),
                "out.nt",
            ),
        ];
        for (writer, name) in writers {
            let path = temp_dir.path().join(name);
            writer.write(&schema, &path).expect("write");
            let content = fs::read_to_string(&path).expect("read");
            assert!(
                content.contains("https://example.org/cellar/b1"),
                "{name} must carry the attached A-box's individual IRI; got:\n{}",
                &content[..content.len().min(400)]
            );
        }
    }

    /// `data` read against the depot schema, whose `Stamp` and `Size`
    /// declare no identifier or key.
    fn depot_abox(data: &str) -> (SchemaDefinition, crate::instances::InstanceSet) {
        abox(
            include_str!("../../panschema-model/tests/fixtures/depot.yaml"),
            data,
        )
    }

    /// The schema `schema_yaml` declares and the records `data` holds.
    fn abox(schema_yaml: &str, data: &str) -> (SchemaDefinition, crate::instances::InstanceSet) {
        let mut schema: SchemaDefinition = serde_norway::from_str(schema_yaml).expect("schema");
        crate::linkml_resolve::materialize_default_range(&mut schema);
        let data: serde_norway::Value = serde_norway::from_str(data).expect("data");
        let set = crate::instances::InstanceSet::from_linkml_data(&schema, &data);
        (schema, set)
    }

    /// The N-Triples of `schema` with `set` as its A-box.
    fn ntriples(
        schema: &SchemaDefinition,
        set: crate::instances::InstanceSet,
        dataset: Option<DatasetDescription>,
    ) -> String {
        let temp_dir = TempDir::new().expect("temp dir");
        let path = temp_dir.path().join("out.nt");
        NTriplesWriter::new()
            .with_instances(set)
            .with_dataset(dataset)
            .write(schema, &path)
            .expect("write");
        fs::read_to_string(&path).expect("read")
    }

    fn depot_ntriples(data: &str, dataset: Option<DatasetDescription>) -> String {
        let (schema, set) = depot_abox(data);
        ntriples(&schema, set, dataset)
    }

    /// A shop whose records span a concrete parent and its subclass (which
    /// takes a mixin and a concrete class as mixins), a record with no
    /// identifier, an enum value, a reference, two classes sharing one
    /// IRI of which only one has a parent, and a class at `dcat:Dataset`.
    const SHOP: &str = "id: https://example.org/shop
name: shop
prefixes:
  shop: https://example.org/shop/
  dcat: http://www.w3.org/ns/dcat#
default_prefix: shop
default_range: string
enums:
  Status:
    permissible_values: {open: {}, shut: {}}
classes:
  Shop:
    tree_root: true
    attributes:
      items: {range: Item, multivalued: true, inlined_as_list: true}
      books: {range: Book, multivalued: true, inlined_as_list: true}
      robots: {range: Android, multivalued: true, inlined_as_list: true}
      catalogs: {range: Catalog, multivalued: true, inlined_as_list: true}
  Being:
    slots: [id]
  Person:
    class_uri: shop:Agent
    is_a: Being
    attributes:
      nickname: {}
  Android:
    class_uri: shop:Agent
    attributes:
      serial: {}
  Catalog:
    class_uri: dcat:Dataset
    is_a: Being
    attributes:
      title: {}
  Item:
    slots: [id, name, status, notes]
    rules:
      - preconditions: {slot_conditions: {status: {equals_string: shut}}}
        postconditions: {slot_conditions: {name: {required: true}}}
  Book:
    is_a: Item
    mixins: [Tagged, Stamped]
    attributes:
      pages: {range: integer}
      related: {range: Item}
  Tagged:
    mixin: true
    attributes:
      tag: {}
  Stamped:
    attributes:
      stamp: {}
  Note:
    attributes:
      text: {}
slots:
  id: {identifier: true}
  name: {}
  status: {range: Status}
  notes: {range: Note, multivalued: true, inlined_as_list: true}
";

    /// A store holding `graph` (N-Triples) and `schema`'s shapes, as a
    /// SHACL engine sees them, and the shapes' Turtle.
    fn with_shapes(schema: &SchemaDefinition, graph: &str) -> (oxigraph::store::Store, String) {
        let shapes = shapes_turtle(schema);
        let store = oracle::load(oxigraph::io::RdfFormat::NTriples, graph);
        store
            .load_from_slice(oxigraph::io::RdfFormat::Turtle, &shapes)
            .expect("shapes load");
        (store, shapes)
    }

    /// `graph` (N-Triples: the OWL and whatever panschema wrote beside it)
    /// and `schema`'s shapes, loaded together as a SHACL engine sees them,
    /// with whether any node carries a predicate a closed shape it falls
    /// under rejects: SHACL's closed-shape rule in SPARQL
    /// (`conformance/probe_closed_shapes.py` runs the same query against
    /// LinkML's own output).
    fn breaks_a_closed_shape(schema: &SchemaDefinition, graph: &str) -> (bool, String) {
        let (store, shapes) = with_shapes(schema, graph);
        let query = format!(
            "ASK {{ ?shape a <{SH_NS}NodeShape> ; <{SH_NS}closed> true ; \
             <{SH_NS}targetClass> ?class . \
             ?record <{RDF_NS}type>/<{RDFS_NS}subClassOf>* ?class . ?record ?p ?o . \
             FILTER NOT EXISTS {{ ?shape <{SH_NS}property>/<{SH_NS}path> ?p }} \
             FILTER NOT EXISTS {{ ?shape <{SH_NS}ignoredProperties>/<{RDF_NS}rest>*/<{RDF_NS}first> ?p }} }}"
        );
        (oracle::ask(&store, &query), format!("{graph}\n{shapes}"))
    }

    /// [`breaks_a_closed_shape`] for the shop's `data`, published as a
    /// described dataset.
    fn shop_breaks_a_closed_shape(data: &str) -> (bool, String) {
        let (schema, set) = abox(SHOP, data);
        let graph = ntriples(&schema, set, Some(worked_example()));
        breaks_a_closed_shape(&schema, &graph)
    }

    #[test]
    fn a_record_breaks_a_closed_shape_only_with_an_undeclared_property() {
        let conforming = "items:
  - {id: i1, name: Lamp, status: open, notes: [{text: fragile}]}
  - {id: i2, name: Vase, status: shut}
books:
  - {id: b1, name: Dune, pages: 412, tag: classic, stamp: first, related: i1}
robots:
  - {serial: r2}
catalogs:
  - {id: c1, title: Spring}
";
        let (broken, content) = shop_breaks_a_closed_shape(conforming);
        assert!(
            !broken,
            "every node panschema writes must conform to the closed shapes: the subclass \
             record under its parent's shape, the note with no identifier, the record whose \
             class shares an IRI with a subclass of another, and the dataset description \
             under a class at `dcat:Dataset`; got:\n{content}"
        );
        let (broken, content) = shop_breaks_a_closed_shape("items:\n  - {id: i1, color: red}\n");
        assert!(
            broken,
            "a record with a property its class does not declare must break its closed \
             shape; got:\n{content}"
        );
    }

    #[test]
    fn a_rule_triggered_by_an_enum_value_names_the_term_a_record_states() {
        let (schema, set) = abox(SHOP, "items:\n  - {id: i2, name: Vase, status: shut}\n");
        let graph = ntriples(&schema, set, None);
        let (store, shapes) = with_shapes(&schema, &graph);
        let precondition = format!(
            "<{SH_NS}or>/<{RDF_NS}first>/<{SH_NS}not>/<{SH_NS}property> \
             [ <{SH_NS}path> ?v ; <{SH_NS}hasValue> ?value ]"
        );
        assert_eq!(
            oracle::select(
                &store,
                &format!("SELECT ?v WHERE {{ ?shape {precondition} . ?record ?v ?value }}")
            ),
            ["https://example.org/shop/status"],
            "each precondition must hold for the record that carries its value, or its \
             rule never applies; got:\n{graph}\n{shapes}"
        );
    }

    /// What the OWL declares a union slot to hold, what a record states
    /// there, and what the shapes ask of it agree.
    #[test]
    fn a_union_slot_is_declared_stated_and_shaped_as_one_kind_of_value() {
        let (schema, set) = abox(
            "id: https://example.org/u
name: u
prefixes:
  u: https://example.org/u/
default_prefix: u
default_range: string
enums:
  Grade:
    permissible_values: {good: {}, '3': {}}
  Mood:
    permissible_values: {calm: {}}
types:
  Measure: {uri: u:Measure, base: str}
  Count: {typeof: integer}
slots:
  state: {range: Mood}
  held: {any_of: [{range: Crate}, {range: Parcel}]}
classes:
  Box:
    tree_root: true
    attributes:
      parcels: {range: Parcel, multivalued: true, inlined_as_list: true}
      crates: {range: Crate, multivalued: true, inlined_as_list: true}
      tickets: {range: Ticket, multivalued: true, inlined_as_list: true}
  Crate:
    attributes:
      id: {identifier: true}
  Ticket:
    attributes:
      id: {identifier: true, range: integer}
  Load:
    attributes:
      weight: {range: integer}
  Parcel:
    slots: [state, held]
    slot_usage:
      state: {any_of: [{range: Mood}, {range: string}]}
      held: {range: string}
    attributes:
      id: {identifier: true}
      boxed: {range: Crate, any_of: [{range: integer}, {range: string}]}
      numbered: {range: Crate, any_of: [{range: integer}]}
      lettered: {range: Crate, any_of: [{range: string, pattern: '^x'}]}
      counted: {range: Ticket, any_of: [{range: integer}]}
      parceled: {range: Crate, any_of: [{range: Parcel}]}
      filed: {range: Crate, any_of: [{range: Parcel}, {range: integer}]}
      ranked: {range: Crate, any_of: [{range: Grade}]}
      marked: {range: Crate, any_of: [{pattern: '^c'}]}
      knotted: {range: Crate, any_of: [{range: string, any_of: [{range: integer}]}]}
      size: {any_of: [{range: decimal}, {range: date}, {range: string}]}
      grade: {any_of: [{range: Grade}, {range: integer}]}
      rank: {range: string, any_of: [{range: Grade}, {range: integer}]}
      pick: {range: Grade, any_of: [{range: string}, {range: Grade}]}
      mood: {any_of: [{range: Grade}, {range: Mood}]}
      when: {any_of: [{any_of: [{range: integer}, {range: date}]}, {range: boolean}]}
      holder: {any_of: [{range: Crate}, {range: integer}]}
      keeper: {any_of: [{range: Crate}, {range: Grade}]}
      owner: {any_of: [{any_of: [{range: Crate}, {range: Parcel}]}]}
      load: {any_of: [{range: Load}, {range: string}]}
      amount: {any_of: [{range: integer, maximum_value: 9}, {range: float}]}
      capped: {any_of: [{range: decimal, maximum_value: 9}]}
      scored:
        range: decimal
        any_of: [{range: integer, maximum_value: 3}, {range: decimal, minimum_value: 7}]
      measure: {any_of: [{range: Measure, any_of: [{range: decimal}, {range: date}]}]}
      count: {range: Count}
    rules:
      - preconditions: {slot_conditions: {grade: {equals_string: good}}}
        postconditions: {slot_conditions: {size: {required: true}}}
      - preconditions: {slot_conditions: {rank: {equals_string: good}}}
        postconditions: {slot_conditions: {size: {required: true}}}
      - preconditions: {slot_conditions: {count: {equals_number: 5}}}
        postconditions: {slot_conditions: {size: {required: true}}}
      - preconditions: {slot_conditions: {keeper: {range: Grade, equals_string: good}}}
        postconditions: {slot_conditions: {size: {required: true}}}
",
            "crates:
  - {id: c1}
tickets:
  - {id: 7}
parcels:
  - id: p1
    size: 2.5
    grade: good
    rank: good
    pick: good
    mood: calm
    state: calm
    when: '2024-01-02'
    holder: c1
    keeper: c1
    owner: c1
    load: {weight: 3}
    amount: 50
    capped: 50
    scored: 2
    measure: '2024-01-02'
    boxed: c1
    held: c1
    numbered: c1
    lettered: c1
    counted: 7
    parceled: c1
    filed: c1
    ranked: c1
    marked: c1
    knotted: c1
  - {id: p2, size: '2024-01-02', grade: 3, when: 5, amount: 5, count: 5, load: heavy}
  - {id: p3, size: big, grade: 7, keeper: good}
",
        );
        let graph = ntriples(&schema, set, None);
        let (store, shapes) = with_shapes(&schema, &graph);
        let u = "https://example.org/u/";
        let xsd = XSD_NS;
        assert_eq!(
            oracle::select(
                &store,
                &format!(
                    "SELECT ?v WHERE {{ ?record a <{u}Parcel> ; ?p ?o \
                     FILTER(STRSTARTS(STR(?p), \"{u}\") && ?p != <{u}id>) \
                     BIND(CONCAT(STRAFTER(STR(?p), \"{u}\"), \" \", \
                          IF(isBlank(?o), \"a node\", IF(isIRI(?o), STR(?o), \
                          CONCAT(STR(?o), \" \", STR(DATATYPE(?o)))))) AS ?v) }}"
                )
            ),
            [
                format!("amount 5 {xsd}integer"),
                format!("amount 50 {xsd}float"),
                format!("boxed {u}c1"),
                format!("capped 50 {xsd}decimal"),
                format!("count 5 {xsd}integer"),
                format!("counted {u}7"),
                format!("filed {u}c1"),
                format!("grade 3 {xsd}string"),
                format!("grade 7 {xsd}integer"),
                format!("grade good {xsd}string"),
                format!("held {u}c1"),
                format!("holder c1 {xsd}string"),
                format!("keeper c1 {xsd}string"),
                format!("keeper good {xsd}string"),
                format!("knotted {u}c1"),
                format!("lettered {u}c1"),
                "load a node".to_string(),
                format!("load heavy {xsd}string"),
                format!("marked {u}c1"),
                format!("measure 2024-01-02 {xsd}string"),
                format!("mood {u}Mood#calm"),
                format!("numbered {u}c1"),
                format!("owner c1 {xsd}string"),
                format!("parceled {u}c1"),
                format!("pick {u}Grade#good"),
                format!("rank good {xsd}string"),
                format!("ranked {u}c1"),
                format!("scored 2 {xsd}decimal"),
                format!("size 2.5 {xsd}decimal"),
                format!("size 2024-01-02 {xsd}date"),
                format!("size big {xsd}string"),
                format!("state {u}Mood#calm"),
                format!("when 2024-01-02 {xsd}date"),
                format!("when 5 {xsd}integer"),
            ],
            "a value is what the first range it meets makes of it: the slot's own range \
             beside the union, then each branch whose facets it meets, a branch's own any_of \
             after it, and a value that breaks every branch's facets still takes the first \
             range that types it. A slot with an enum for its own range, or branches that \
             name only enums, holds value IRIs. Any other union holds literals, so an enum \
             value is its name and a record the identifier it is cited by, and a record \
             inlined there is a node; got:\n{graph}"
        );
        let owl = "http://www.w3.org/2002/07/owl#";
        assert_eq!(
            oracle::select(
                &store,
                &format!(
                    "SELECT ?v WHERE {{ ?p a <{owl}ObjectProperty> \
                     BIND(STRAFTER(STR(?p), \"{u}\") AS ?v) }}"
                )
            ),
            [
                "boxed", "counted", "crates", "filed", "held", "knotted", "lettered", "marked",
                "mood", "numbered", "parceled", "parcels", "pick", "ranked", "state", "tickets"
            ],
            "a slot is an object property when its own range is a class or an enum, or its \
             branches name only classes or only enums, and a `slot_usage` that puts a union \
             over an enum range leaves it one; got:\n{graph}"
        );
        assert_eq!(
            oracle::select(
                &store,
                &format!(
                    "SELECT ?v WHERE {{ <{u}mood> <{RDFS_NS}range>/<{owl}unionOf>/\
                     <{RDF_NS}rest>*/<{RDF_NS}first> ?enum \
                     BIND(STRAFTER(STR(?enum), \"{u}\") AS ?v) }}"
                )
            ),
            ["Grade", "Mood"],
            "a union of enums ranges over the union of their classes; got:\n{graph}"
        );
        assert_eq!(
            oracle::select(
                &store,
                &format!(
                    "SELECT ?v WHERE {{ {{ ?p a <{owl}DatatypeProperty> . ?record ?p ?o \
                     FILTER(isIRI(?o)) }} UNION {{ ?p a <{owl}ObjectProperty> . \
                     ?record ?p ?o FILTER(isLiteral(?o)) }} UNION \
                     {{ ?p a <{owl}DatatypeProperty> ; <{RDFS_NS}range> ?o \
                     FILTER(!STRSTARTS(STR(?o), \"{xsd}\") \
                            && NOT EXISTS {{ ?o a <{RDFS_NS}Datatype> }}) }} UNION \
                     {{ <{u}rank> <{RDFS_NS}range> ?o BIND(<{u}rank> AS ?p) }} \
                     BIND(STRAFTER(STR(?p), \"{u}\") AS ?v) }}"
                )
            ),
            Vec::<String>::new(),
            "a record states a literal on a datatype property and an IRI on an object \
             property, a datatype property ranges over a datatype alone, and the default \
             range a union replaces is not the property's range; got:\n{graph}"
        );
        // A shape `?s` asks these of a value `?o`.
        let breaks = |s: &str| {
            format!(
                "{{ {s} <{SH_NS}datatype> ?datatype \
                    FILTER(!isLiteral(?o) || DATATYPE(?o) != ?datatype) }} UNION \
                 {{ {s} <{SH_NS}in> ?allowed \
                    FILTER NOT EXISTS {{ ?allowed <{RDF_NS}rest>*/<{RDF_NS}first> ?o }} }} UNION \
                 {{ {s} <{SH_NS}class> ?class FILTER NOT EXISTS {{ ?o a ?class }} }} UNION \
                 {{ {s} <{SH_NS}maxInclusive> ?max FILTER(?o > ?max) }} UNION \
                 {{ {s} <{SH_NS}minInclusive> ?min FILTER(?o < ?min) }}"
            )
        };
        let member = format!(
            "?members <{RDF_NS}rest>*/<{RDF_NS}first>/\
             (<{SH_NS}or>/<{RDF_NS}rest>*/<{RDF_NS}first>)* ?member \
             FILTER NOT EXISTS {{ ?member <{SH_NS}or> ?nested }}"
        );
        assert_eq!(
            oracle::select(
                &store,
                &format!(
                    "SELECT ?v WHERE {{ ?shape <{SH_NS}property> ?property . \
                     ?property <{SH_NS}path> ?path ; <{SH_NS}or> ?members . ?record ?path ?o . \
                     FILTER(NOT EXISTS {{ {member} FILTER NOT EXISTS {{ {} }} }} \
                     || EXISTS {{ {} }}) \
                     BIND(CONCAT(STRAFTER(STR(?path), \"{u}\"), \" \", STR(?o)) AS ?v) }}",
                    breaks("?member"),
                    breaks("?property"),
                )
            ),
            [
                "capped 50".to_string(),
                format!("filed {u}c1"),
                format!("knotted {u}c1"),
                format!("numbered {u}c1"),
                format!("parceled {u}c1"),
                format!("ranked {u}c1"),
            ],
            "every value under a union must meet one of its members and what its property \
             shape states beside them: a record's IRI meets a scalar branch that admits the \
             value citing it, and a class or enum branch as its own member asks, as `verify` \
             reads them, so only the value above its branch's bound and the records no branch \
             admits break one. A citing branch's facets are left to `verify`, so `lettered` \
             meets its shape where `verify` rejects it; got:\n{graph}\n{shapes}"
        );
        assert_eq!(
            oracle::select(
                &store,
                &format!(
                    "SELECT ?v WHERE {{ ?property <{SH_NS}path> ?path ; <{SH_NS}or> ?members \
                     BIND(STRAFTER(STR(?path), \"{u}\") AS ?v) }}"
                )
            ),
            [
                "amount", "boxed", "capped", "counted", "filed", "grade", "held", "holder",
                "keeper", "knotted", "lettered", "load", "marked", "measure", "mood", "numbered",
                "owner", "parceled", "pick", "rank", "ranked", "scored", "size", "state", "when"
            ],
            "each union the values were checked against is written; got:\n{shapes}"
        );
        assert_eq!(
            oracle::select(
                &store,
                &format!(
                    "SELECT ?v WHERE {{ ?shape <{SH_NS}or>/<{RDF_NS}first>/<{SH_NS}not>/\
                     <{SH_NS}property> ?condition . \
                     ?condition <{SH_NS}path> ?path ; <{SH_NS}hasValue> ?value . \
                     ?record ?path ?value \
                     FILTER NOT EXISTS {{ ?condition <{SH_NS}datatype> ?datatype \
                        FILTER(!isLiteral(?value) || DATATYPE(?value) != ?datatype) }} \
                     BIND(STRAFTER(STR(?path), \"{u}\") AS ?v) }}"
                )
            ),
            ["count", "grade", "keeper", "rank"],
            "a rule's precondition names the term the record states, under a union, at a \
             range that types nothing, and where the condition names a range of its own, \
             with nothing beside it the record fails; got:\n{graph}\n{shapes}"
        );
    }

    #[test]
    fn a_whole_number_is_an_integer_as_far_as_a_float_holds_one_exactly() {
        use crate::instances::ScalarValue;
        for (n, authored) in [
            (5.0, ScalarValue::Integer(5)),
            (-3.0, ScalarValue::Integer(-3)),
            (5.5, ScalarValue::Float(5.5)),
            (
                9_007_199_254_740_991.0,
                ScalarValue::Integer(9_007_199_254_740_991),
            ),
            (
                9_007_199_254_740_992.0,
                ScalarValue::Float(9_007_199_254_740_992.0),
            ),
            (-1e300, ScalarValue::Float(-1e300)),
        ] {
            assert_eq!(as_authored_number(n), authored, "{n}");
        }
    }

    #[test]
    fn an_owl_sources_individuals_conform_to_its_closed_shapes() {
        use crate::io::Reader;
        let schema = crate::owl_reader::OwlReader::new()
            .read(Path::new("tests/fixtures/reference.ttl"))
            .expect("reference.ttl reads");
        let temp_dir = TempDir::new().expect("temp dir");
        let path = temp_dir.path().join("out.nt");
        NTriplesWriter::new().write(&schema, &path).expect("write");
        let graph = fs::read_to_string(&path).expect("read");
        assert!(
            graph.contains("\"Fido\""),
            "the individual must keep its label; got:\n{graph}"
        );
        let (broken, content) = breaks_a_closed_shape(&schema, &graph);
        assert!(
            !broken,
            "an individual read from OWL keeps its `rdfs:label`, so the shapes of its \
             classes must ignore it; got:\n{content}"
        );
    }

    /// What each RDF writer writes for `schema` with `set` as its A-box:
    /// the file's name, its text, and an independent store loaded from
    /// it, so a claim is about the graph a reader gets, whatever the
    /// syntax spells.
    fn each_rdf_serialization(
        schema: &SchemaDefinition,
        set: &crate::instances::InstanceSet,
        dataset: Option<DatasetDescription>,
    ) -> Vec<(&'static str, String, oxigraph::store::Store)> {
        use oxigraph::io::RdfFormat;
        let writers: [(Box<dyn Writer>, &str, RdfFormat); 4] = [
            (
                Box::new(
                    crate::owl_writer::OwlWriter::new()
                        .with_instances(set.clone())
                        .with_dataset(dataset.clone()),
                ),
                "out.ttl",
                RdfFormat::Turtle,
            ),
            (
                Box::new(
                    JsonLdWriter::new()
                        .with_instances(set.clone())
                        .with_dataset(dataset.clone()),
                ),
                "out.jsonld",
                RdfFormat::JsonLd {
                    profile: oxigraph::io::JsonLdProfileSet::empty(),
                },
            ),
            (
                Box::new(
                    RdfXmlWriter::new()
                        .with_instances(set.clone())
                        .with_dataset(dataset.clone()),
                ),
                "out.rdf",
                RdfFormat::RdfXml,
            ),
            (
                Box::new(
                    NTriplesWriter::new()
                        .with_instances(set.clone())
                        .with_dataset(dataset),
                ),
                "out.nt",
                RdfFormat::NTriples,
            ),
        ];
        let temp_dir = TempDir::new().expect("temp dir");
        writers
            .into_iter()
            .map(|(writer, name, format)| {
                let path = temp_dir.path().join(name);
                writer.write(schema, &path).expect("write");
                let content = fs::read_to_string(&path).expect("read");
                let store = oracle::load(format, &content);
                (name, content, store)
            })
            .collect()
    }

    const DEPOT: &str = "https://example.org/depot/";

    #[test]
    fn each_rdf_writer_makes_a_record_with_no_identifier_a_blank_node() {
        let (schema, set) = depot_abox(
            "parcels:\n  - id: p1\n    stamps:\n      - {name: north, size: {width: 4}}\n",
        );
        let held = format!(
            "ASK {{ <{DEPOT}p1> <{DEPOT}stamps> ?stamp . \
             ?stamp a <{DEPOT}Stamp> ; <{DEPOT}name> \"north\" ; <{DEPOT}size> ?size . \
             ?size a <{DEPOT}Size> ; <{DEPOT}width> 4 . \
             FILTER(isBlank(?stamp) && isBlank(?size) && ?stamp != ?size) }}"
        );
        let named = format!(
            "ASK {{ ?record a ?class . \
             FILTER(?class IN (<{DEPOT}Stamp>, <{DEPOT}Size>) && isIRI(?record)) }}"
        );
        let asserted_a_name = format!(
            "ASK {{ ?record ?says ?name . FILTER(isBlank(?record) && \
             (?says = <{RDFS_NS}label> || ?name = <{OWL_NS}NamedIndividual>)) }}"
        );
        for (name, content, store) in each_rdf_serialization(&schema, &set, None) {
            assert!(
                oracle::ask(&store, &held),
                "{name}: the parcel holds a blank stamp holding another blank node, its size; \
                 got:\n{content}"
            );
            assert!(
                !oracle::ask(&store, &named),
                "{name}: a stamp or a size was given an IRI; got:\n{content}"
            );
            assert!(
                !oracle::ask(&store, &asserted_a_name),
                "{name}: a blank node is labeled or typed a named individual; got:\n{content}"
            );
        }
    }

    /// Both datasets hold a stamp at `stamps[0]`. Concatenated N-Triples
    /// share blank-node labels across what were two documents, so a label
    /// spelled from the place alone would make the two stamps one node
    /// with both sizes.
    #[test]
    fn anonymous_records_of_two_datasets_stay_apart_when_concatenated() {
        let combined = [3, 4]
            .map(|width| {
                depot_ntriples(
                    &format!("stamps:\n  - {{name: north, size: {{width: {width}}}}}\n"),
                    None,
                )
            })
            .concat();
        let store = oracle::load(oxigraph::io::RdfFormat::NTriples, &combined);
        let two_stamps = format!(
            "ASK {{ ?a <{DEPOT}size>/<{DEPOT}width> 3 . ?b <{DEPOT}size>/<{DEPOT}width> 4 . \
             FILTER(?a != ?b) }}"
        );
        assert!(
            oracle::ask(&store, &two_stamps),
            "each dataset keeps its own stamp; got:\n{combined}"
        );
        let merged = format!("ASK {{ ?stamp <{DEPOT}size> ?a, ?b . FILTER(?a != ?b) }}");
        assert!(
            !oracle::ask(&store, &merged),
            "one stamp holds both sizes; got:\n{combined}"
        );
    }

    #[test]
    fn a_rerun_spells_the_same_blank_nodes() {
        let data = "stamps:\n  - {name: north, size: {width: 3}}\n";
        assert_eq!(depot_ntriples(data, None), depot_ntriples(data, None));
    }

    /// The same records under two names are two datasets, so what the
    /// records say cannot be what tells their blank nodes apart.
    #[test]
    fn two_described_datasets_holding_the_same_records_stay_apart_when_concatenated() {
        let combined = ["worked-example", "benchmark"]
            .map(|identifier| {
                depot_ntriples(
                    "stamps:\n  - {name: north}\n",
                    Some(DatasetDescription {
                        identifier: identifier.to_string(),
                        ..worked_example()
                    }),
                )
            })
            .concat();
        let store = oracle::load(oxigraph::io::RdfFormat::NTriples, &combined);
        let two_stamps =
            format!("ASK {{ ?a a <{DEPOT}Stamp> . ?b a <{DEPOT}Stamp> . FILTER(?a != ?b) }}");
        assert!(
            oracle::ask(&store, &two_stamps),
            "the two datasets' stamps are one node; got:\n{combined}"
        );
    }

    #[test]
    fn a_described_datasets_blank_nodes_keep_their_labels_when_another_record_changes() {
        let before = depot_ntriples("stamps:\n  - {name: north}\n", Some(worked_example()));
        let after = depot_ntriples(
            "stamps:\n  - {name: north}\n  - {name: south}\n",
            Some(worked_example()),
        );
        let north: Vec<&str> = before
            .lines()
            .filter(|line| line.starts_with("_:record-"))
            .collect();
        assert!(
            !north.is_empty(),
            "the stamp is a blank node; got:\n{before}"
        );
        for line in north {
            assert!(
                after.contains(line),
                "adding a stamp relabeled the first one: `{line}` is gone from:\n{after}"
            );
        }
    }

    fn worked_example() -> DatasetDescription {
        DatasetDescription {
            identifier: "worked-example".to_string(),
            version: "0.2.1".to_string(),
            conforms_to: Some("https://example.org/cellar".to_string()),
        }
    }

    fn records() -> crate::source::DeclaredDataset {
        crate::source::DeclaredDataset {
            name: "records".to_string(),
            version: "1.0.0".to_string(),
            dep_key: "catalog".to_string(),
            schema: None,
        }
    }

    #[test]
    fn a_declared_dataset_conforms_to_its_schemas_id() {
        let (schema, _) = abox_fixture();
        assert_eq!(
            DatasetDescription::declared(&records(), &schema),
            DatasetDescription {
                identifier: "records".to_string(),
                version: "1.0.0".to_string(),
                conforms_to: Some("https://example.org/cellar".to_string()),
            }
        );
    }

    fn dataset_subjects(graph: &FastGraph) -> usize {
        use sophia::api::graph::Graph;
        let dataset_class = make_iri(&format!("{DCAT_NS}Dataset")).unwrap();
        graph
            .triples_matching(
                sophia::api::term::matcher::Any,
                [rdf::type_],
                [dataset_class],
            )
            .count()
    }

    #[test]
    fn each_rdf_writer_with_a_dataset_names_it() {
        let (schema, set) = abox_fixture();
        let query = format!(
            "ASK {{ ?d a <{DCAT_NS}Dataset> ; <{DCTERMS_NS}identifier> \"worked-example\" ; \
             <{DCAT_NS}version> \"0.2.1\" ; <{DCTERMS_NS}conformsTo> <https://example.org/cellar> }}"
        );
        for (name, content, store) in each_rdf_serialization(&schema, &set, Some(worked_example()))
        {
            assert!(
                oracle::ask(&store, &query),
                "{name} must name its dataset; got:\n{content}"
            );
        }
    }

    /// Concatenating N-Triples files is the usual way to combine them, and
    /// a blank-node label is then shared across what were two documents,
    /// so two datasets must not share a label and merge into one node
    /// carrying both names.
    #[test]
    fn two_datasets_concatenated_stay_two_nodes() {
        let (schema, set) = abox_fixture();
        let combined = ["worked-example", "benchmark"]
            .map(|identifier| {
                let dataset = DatasetDescription {
                    identifier: identifier.to_string(),
                    ..worked_example()
                };
                ntriples(&schema, set.clone(), Some(dataset))
            })
            .concat();
        let store = oracle::load(oxigraph::io::RdfFormat::NTriples, &combined);
        let merged =
            format!("ASK {{ ?d <{DCTERMS_NS}identifier> \"worked-example\", \"benchmark\" }}");
        assert!(
            !oracle::ask(&store, &merged),
            "one node holds both names; got:\n{combined}"
        );
    }

    #[test]
    fn a_graph_without_a_dataset_description_has_no_dataset_node() {
        let (schema, set) = abox_fixture();
        let graph = build_rdf_graph_for_dataset(&schema, Some(&set), None).expect("graph");
        assert_eq!(dataset_subjects(&graph), 0);
    }

    #[test]
    fn a_dataset_description_is_one_node() {
        let (schema, set) = abox_fixture();
        let graph = build_rdf_graph_for_dataset(&schema, Some(&set), Some(&worked_example()))
            .expect("graph");
        assert_eq!(dataset_subjects(&graph), 1);
    }

    #[test]
    fn a_dataset_whose_schema_has_no_id_states_no_conformance() {
        use sophia::api::graph::Graph;
        let (schema, set) = abox_fixture();
        let dataset = DatasetDescription {
            conforms_to: None,
            ..worked_example()
        };
        let graph =
            build_rdf_graph_for_dataset(&schema, Some(&set), Some(&dataset)).expect("graph");
        let conforms_to = make_iri(&format!("{DCTERMS_NS}conformsTo")).unwrap();
        assert_eq!(
            graph
                .triples_matching(
                    sophia::api::term::matcher::Any,
                    [conforms_to],
                    sophia::api::term::matcher::Any
                )
                .count(),
            0
        );
    }

    fn create_test_schema() -> SchemaDefinition {
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some("http://example.org/test".to_string());
        schema.title = Some("Test Ontology".to_string());
        schema.description = Some("A test ontology.".to_string());
        schema.version = Some("1.0.0".to_string());

        let mut animal = ClassDefinition::new("Animal");
        animal.class_uri = Some("http://example.org/test#Animal".to_string());
        animal.description = Some("A living creature.".to_string());
        schema.classes.insert("Animal".to_string(), animal);

        let mut dog = ClassDefinition::new("Dog");
        dog.class_uri = Some("http://example.org/test#Dog".to_string());
        dog.is_a = Some("Animal".to_string());
        schema.classes.insert("Dog".to_string(), dog);

        let mut has_name = SlotDefinition::new("hasName");
        has_name.slot_uri = Some("http://example.org/test#hasName".to_string());
        has_name.range = Some("string".to_string());
        schema.slots.insert("hasName".to_string(), has_name);

        schema
    }

    #[test]
    fn build_rdf_graph_creates_valid_graph() {
        let schema = create_test_schema();
        let graph = build_rdf_graph(&schema).expect("Failed to build graph");

        // Graph should have triples
        assert!(graph.triples().count() > 0);
    }

    #[test]
    fn jsonld_writer_produces_output() {
        let schema = create_test_schema();
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let output_path = temp_dir.path().join("output.jsonld");

        let writer = JsonLdWriter::new();
        writer
            .write(&schema, &output_path)
            .expect("Failed to write JSON-LD");

        assert!(output_path.exists());
        let content = fs::read_to_string(&output_path).expect("Failed to read output");
        assert!(content.contains("http://example.org/test"));
    }

    #[test]
    fn rdfxml_writer_produces_output() {
        let schema = create_test_schema();
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let output_path = temp_dir.path().join("output.rdf");

        let writer = RdfXmlWriter::new();
        writer
            .write(&schema, &output_path)
            .expect("Failed to write RDF/XML");

        assert!(output_path.exists());
        let content = fs::read_to_string(&output_path).expect("Failed to read output");
        assert!(content.contains("rdf:RDF"));
        assert!(content.contains("http://example.org/test"));
    }

    #[test]
    fn ntriples_writer_produces_output() {
        let schema = create_test_schema();
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let output_path = temp_dir.path().join("output.nt");

        let writer = NTriplesWriter::new();
        writer
            .write(&schema, &output_path)
            .expect("Failed to write N-Triples");

        assert!(output_path.exists());
        let content = fs::read_to_string(&output_path).expect("Failed to read output");
        assert!(content.contains("<http://example.org/test>"));
    }

    #[test]
    fn jsonld_writer_format_id() {
        let writer = JsonLdWriter::new();
        assert_eq!(writer.format_id(), "jsonld");
    }

    #[test]
    fn rdfxml_writer_format_id() {
        let writer = RdfXmlWriter::new();
        assert_eq!(writer.format_id(), "rdfxml");
    }

    #[test]
    fn ntriples_writer_format_id() {
        let writer = NTriplesWriter::new();
        assert_eq!(writer.format_id(), "ntriples");
    }

    // ----- CURIE expansion --------------------------------------------

    fn schema_with_prefixes() -> SchemaDefinition {
        let mut schema = SchemaDefinition::new("s");
        schema.id = Some("http://example.org/s".to_string());
        schema.prefixes.insert(
            "cco".to_string(),
            "https://www.commoncoreontologies.org/".to_string(),
        );
        schema.prefixes.insert(
            "obo".to_string(),
            "http://purl.obolibrary.org/obo/".to_string(),
        );
        schema
    }

    #[test]
    fn build_rdf_graph_expands_class_uri_curies() {
        // End-to-end: a class with a CURIE `class_uri` produces an
        // absolute IRI in the emitted graph, NOT a relative `cco:foo`
        // term that downstream parsers would interpret as an empty-base
        // relative reference.
        use sophia::api::term::Term;
        use sophia::api::triple::Triple;

        let mut schema = schema_with_prefixes();
        let mut act = ClassDefinition::new("Act");
        act.class_uri = Some("cco:ont00000005".to_string());
        schema.classes.insert("Act".to_string(), act);
        let graph = build_rdf_graph(&schema).unwrap();

        let expected_iri = "https://www.commoncoreontologies.org/ont00000005";
        let found = graph.triples().any(|t| {
            let triple = t.unwrap();
            triple.s().iri().is_some_and(|i| i.as_str() == expected_iri)
        });
        assert!(found, "expected expanded class IRI in graph; got none");
    }

    #[test]
    fn a_slot_at_a_reserved_vocabulary_term_is_not_redeclared() {
        let mut schema = schema_with_prefixes();
        let mut item = ClassDefinition::new("Item");
        let mut name = SlotDefinition::new("name");
        name.slot_uri = Some(format!("{RDFS_NS}label"));
        item.attributes.insert("name".to_string(), name);
        item.attributes
            .insert("size".to_string(), SlotDefinition::new("size"));
        schema.classes.insert("Item".to_string(), item);
        let graph = build_rdf_graph(&schema).expect("graph");
        let subjects: std::collections::BTreeSet<String> = graph
            .triples()
            .filter_map(|t| node_name(t.expect("triple")[0]))
            .collect();
        assert!(
            !subjects.contains(&format!("{RDFS_NS}label")),
            "`rdfs:label` is RDFS's to declare: typing it a datatype property with the \
             class as its domain would make every labeled term an instance of the class"
        );
        assert!(
            subjects.iter().any(|s| s.ends_with("size")),
            "a slot at the schema's own IRI must still be declared; got {subjects:?}"
        );
    }

    #[test]
    fn a_slot_at_a_foreign_term_is_declared_by_its_type_alone() {
        let schema: SchemaDefinition = serde_norway::from_str(
            "name: main
id: https://example.org/main
prefixes:
  main: https://example.org/main/
  lib: https://example.org/lib/
  dcterms: http://purl.org/dc/terms/
  schema: http://schema.org/
  rdfs: http://www.w3.org/2000/01/rdf-schema#
default_prefix: main
default_range: string
classes:
  Item:
    slots: [plain, title, renamed, creator, count, related, linked, caption]
    attributes:
      name: {slot_uri: 'schema:name', description: what the item is called}
slots:
  plain: {description: a native slot}
  title: {slot_uri: 'dcterms:title', description: a title, domain: Item, range: string}
  renamed: {slot_uri: 'main:labelText'}
  creator: {slot_uri: 'dcterms:creator', definition_uri: 'lib:creator'}
  count: {slot_uri: 'lib:count', definition_uri: 'lib:count', range: integer}
  related:
    slot_uri: 'dcterms:relation'
    range: Item
    is_a: plain
    symmetric: true
    deprecated: use title
    exact_mappings: ['schema:isRelatedTo']
  linked:
    slot_uri: 'dcterms:references'
    range: Item
    inverse: related
    asymmetric: true
    reflexive: true
    irreflexive: true
    transitive: true
    close_mappings: ['schema:citation']
    related_mappings: ['schema:mentions']
    narrow_mappings: ['schema:isBasedOn']
    broad_mappings: ['schema:about']
  caption: {slot_uri: 'rdfs:label', deprecated: use title}
",
        )
        .expect("parse");
        let graph = build_rdf_graph(&schema).expect("graph");
        let said = |subject: &str| -> Vec<String> {
            let mut said: Vec<String> = graph
                .triples()
                .map(|t| t.expect("triple"))
                .filter(|t| node_name(t[0]).as_deref() == Some(subject))
                .map(|t| {
                    let short = |iri: String| {
                        iri.rsplit(['/', '#'])
                            .next()
                            .unwrap_or_default()
                            .to_string()
                    };
                    let object = node_name(t[2]).map(short).unwrap_or_else(|| "_".into());
                    format!("{} {object}", short(node_name(t[1]).unwrap_or_default()))
                })
                .collect();
            said.sort();
            said
        };
        for (term, kind) in [
            ("http://purl.org/dc/terms/title", "DatatypeProperty"),
            ("http://schema.org/name", "DatatypeProperty"),
            ("http://purl.org/dc/terms/creator", "DatatypeProperty"),
            ("http://purl.org/dc/terms/relation", "ObjectProperty"),
            ("http://purl.org/dc/terms/references", "ObjectProperty"),
        ] {
            assert_eq!(
                said(term),
                [format!("type {kind}")],
                "a term another vocabulary mints is declared by its property type alone"
            );
        }
        assert_eq!(
            said(&format!("{RDFS_NS}label")),
            Vec::<String>::new(),
            "an RDFS term is RDFS's to declare"
        );
        for own in [
            "https://example.org/main/plain",
            "https://example.org/main/labelText",
        ] {
            assert!(
                said(own).iter().any(|s| s.starts_with("label ")),
                "a slot at its own schema's IRI is declared in full: {own} {:?}",
                said(own)
            );
        }
        assert_eq!(
            said("https://example.org/lib/count"),
            ["label _", "range integer", "type DatatypeProperty"],
            "an imported slot is judged against its `definition_uri`'s namespace"
        );
        let omissions = foreign_slot_omissions(&schema);
        assert_eq!(
            omissions,
            [
                ForeignSlotOmission {
                    slot: "caption".into(),
                    term: format!("{RDFS_NS}label"),
                    omitted: vec!["deprecated"],
                },
                ForeignSlotOmission {
                    slot: "linked".into(),
                    term: "http://purl.org/dc/terms/references".into(),
                    omitted: vec![
                        "inverse",
                        "asymmetric",
                        "reflexive",
                        "irreflexive",
                        "transitive",
                        "close_mappings",
                        "related_mappings",
                        "narrow_mappings",
                        "broad_mappings",
                    ],
                },
                ForeignSlotOmission {
                    slot: "related".into(),
                    term: "http://purl.org/dc/terms/relation".into(),
                    omitted: vec!["is_a", "symmetric", "deprecated", "exact_mappings"],
                },
                ForeignSlotOmission {
                    slot: "title".into(),
                    term: "http://purl.org/dc/terms/title".into(),
                    omitted: vec!["domain"],
                },
            ],
            "what a slot states of a borrowed or reserved term beyond its type is left out"
        );
        assert!(
            omissions[0]
                .message()
                .contains("which the OWL does not declare")
                && omissions[2]
                    .message()
                    .contains("states only the property type"),
            "a reserved term is reported as undeclared, a borrowed one as declared by its type: \
             {:?}",
            omissions
                .iter()
                .map(ForeignSlotOmission::message)
                .collect::<Vec<_>>()
        );
        let writers: [Box<dyn Writer>; 4] = [
            Box::new(crate::owl_writer::OwlWriter::new()),
            Box::new(JsonLdWriter::new()),
            Box::new(RdfXmlWriter::new()),
            Box::new(NTriplesWriter::new()),
        ];
        for writer in writers {
            assert_eq!(
                writer.projection_gaps(&schema),
                omissions
                    .iter()
                    .map(ForeignSlotOmission::message)
                    .collect::<Vec<_>>(),
                "{} reports each omission among its gaps",
                writer.format_id()
            );
        }
    }

    #[test]
    fn build_rdf_graph_emits_subclass_of_per_mixin() {
        // LinkML treats mixins as multiple inheritance; each mixin must
        // produce its own rdfs:subClassOf alongside the is_a parent.
        use sophia::api::term::Term;
        use sophia::api::triple::Triple;

        let mut schema = schema_with_prefixes();
        for name in ["Parent", "MixinA", "MixinB"] {
            let mut def = ClassDefinition::new(name);
            def.class_uri = Some(format!("http://example.org/s#{name}"));
            schema.classes.insert(name.to_string(), def);
        }
        let mut child = ClassDefinition::new("Child");
        child.class_uri = Some("http://example.org/s#Child".to_string());
        child.is_a = Some("Parent".to_string());
        child.mixins = vec!["MixinA".to_string(), "MixinB".to_string()];
        schema.classes.insert("Child".to_string(), child);

        let graph = build_rdf_graph(&schema).unwrap();
        let subclass_iri = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
        let child_iri = "http://example.org/s#Child";
        let parents: std::collections::BTreeSet<String> = graph
            .triples()
            .filter_map(|t| {
                let triple = t.ok()?;
                let s = triple.s().iri()?.as_str().to_string();
                let p = triple.p().iri()?.as_str().to_string();
                let o = triple.o().iri()?.as_str().to_string();
                (s == child_iri && p == subclass_iri).then_some(o)
            })
            .collect();
        assert_eq!(
            parents,
            [
                "http://example.org/s#MixinA",
                "http://example.org/s#MixinB",
                "http://example.org/s#Parent"
            ]
            .iter()
            .map(|s| s.to_string())
            .collect()
        );
    }

    #[test]
    fn build_rdf_graph_emits_skos_mapping_triples_for_classes() {
        // Authors ground their classes in upstream ontologies via
        // exact_mappings / close_mappings / related_mappings. Each
        // mapping must surface as a triple under the matching SKOS
        // predicate — without this, the reuse story is invisible in
        // the emitted RDF and the schema looks like an isolated graph.
        use sophia::api::term::Term;
        use sophia::api::triple::Triple;

        let mut schema = schema_with_prefixes();
        schema
            .prefixes
            .insert("cito".to_string(), "http://purl.org/spar/cito/".to_string());
        let mut act = ClassDefinition::new("Act");
        act.exact_mappings = vec!["obo:BFO_0000015".into()];
        act.close_mappings = vec!["cito:supports".into()];
        schema.classes.insert("Act".to_string(), act);

        let graph = build_rdf_graph(&schema).unwrap();

        let exact_match = format!("{SKOS_NS}exactMatch");
        let close_match = format!("{SKOS_NS}closeMatch");
        let bfo_iri = "http://purl.obolibrary.org/obo/BFO_0000015";
        let cito_iri = "http://purl.org/spar/cito/supports";

        let has_exact = graph.triples().any(|t| {
            let triple = t.unwrap();
            triple.p().iri().is_some_and(|i| i.as_str() == exact_match)
                && triple.o().iri().is_some_and(|i| i.as_str() == bfo_iri)
        });
        let has_close = graph.triples().any(|t| {
            let triple = t.unwrap();
            triple.p().iri().is_some_and(|i| i.as_str() == close_match)
                && triple.o().iri().is_some_and(|i| i.as_str() == cito_iri)
        });
        assert!(has_exact, "expected skos:exactMatch triple for BFO mapping");
        assert!(
            has_close,
            "expected skos:closeMatch triple for CiTO mapping"
        );
    }

    #[test]
    fn build_rdf_graph_emits_skos_mapping_triples_for_slots() {
        // Same shape as the class test, but for slots: a property
        // with cross-ontology mappings produces SKOS triples on the
        // slot's IRI.
        use sophia::api::term::Term;
        use sophia::api::triple::Triple;

        let mut schema = schema_with_prefixes();
        schema
            .prefixes
            .insert("cito".to_string(), "http://purl.org/spar/cito/".to_string());
        let mut supports = SlotDefinition::new("supports");
        supports.exact_mappings = vec!["cito:supports".into()];
        schema.slots.insert("supports".to_string(), supports);

        let graph = build_rdf_graph(&schema).unwrap();

        let exact_match = format!("{SKOS_NS}exactMatch");
        let cito_iri = "http://purl.org/spar/cito/supports";

        let has_exact = graph.triples().any(|t| {
            let triple = t.unwrap();
            triple.p().iri().is_some_and(|i| i.as_str() == exact_match)
                && triple.o().iri().is_some_and(|i| i.as_str() == cito_iri)
        });
        assert!(
            has_exact,
            "expected skos:exactMatch triple for slot mapping"
        );
    }

    #[test]
    fn build_rdf_graph_emits_owl_characteristic_axioms_for_slots() {
        // OWL relationship characteristics are the semantic payoff: a slot
        // declared `transitive`/`symmetric` must emit the corresponding
        // `owl:<Name>Property` type axiom so a reasoner can use it.
        use sophia::api::term::Term;
        use sophia::api::triple::Triple;

        let mut schema = schema_with_prefixes();
        schema
            .classes
            .insert("Claim".to_string(), ClassDefinition::new("Claim"));
        let mut refines = SlotDefinition::new("refines");
        refines.range = Some("Claim".into()); // object property
        refines.transitive = true;
        refines.symmetric = true;
        schema.slots.insert("refines".to_string(), refines);

        let graph = build_rdf_graph(&schema).unwrap();
        let rdf_type = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
        let has_type = |obj: String| {
            graph.triples().any(|t| {
                let tr = t.unwrap();
                tr.p().iri().is_some_and(|i| i.as_str() == rdf_type)
                    && tr.o().iri().is_some_and(|i| i.as_str() == obj)
            })
        };
        assert!(
            has_type(format!("{OWL_NS}TransitiveProperty")),
            "expected owl:TransitiveProperty axiom"
        );
        assert!(
            has_type(format!("{OWL_NS}SymmetricProperty")),
            "expected owl:SymmetricProperty axiom"
        );
        assert!(
            !has_type(format!("{OWL_NS}ReflexiveProperty")),
            "unset characteristics must not be emitted"
        );
    }

    #[test]
    fn build_rdf_graph_does_not_fabricate_an_xsd_datatype_for_an_enum_range() {
        // A slot ranged on an enum is neither an object property nor an XSD
        // scalar. Falling through to the scalar mapping fabricates a
        // nonexistent `xsd:{EnumName}` as its rdfs:range; the enum must be
        // guarded (no rdfs:range yet), the way the SHACL/Postgres writers do.
        use crate::linkml::EnumDefinition;
        use sophia::api::term::Term;
        use sophia::api::triple::Triple;

        let mut schema = schema_with_prefixes();
        schema.enums.insert(
            "PriorityLevel".to_string(),
            EnumDefinition::new("PriorityLevel"),
        );
        let mut priority = SlotDefinition::new("priority");
        priority.range = Some("PriorityLevel".into());
        schema.slots.insert("priority".to_string(), priority);

        let graph = build_rdf_graph(&schema).unwrap();
        let rdfs_range = "http://www.w3.org/2000/01/rdf-schema#range";
        let fabricated = "http://www.w3.org/2001/XMLSchema#PriorityLevel";
        let has_fabricated_range = graph.triples().any(|t| {
            let tr = t.unwrap();
            tr.p().iri().is_some_and(|i| i.as_str() == rdfs_range)
                && tr.o().iri().is_some_and(|i| i.as_str() == fabricated)
        });
        assert!(
            !has_fabricated_range,
            "an enum range must not emit a fabricated xsd:{{EnumName}} rdfs:range"
        );
    }

    #[test]
    fn build_rdf_graph_emits_owl_deprecated() {
        // A class or slot marked `deprecated:` emits `owl:deprecated true`
        // on its IRI (a Rust bool serializes as an `xsd:boolean` literal),
        // so downstream consumers see the element is sunset. Undeprecated
        // elements emit no such triple.
        use sophia::api::term::Term;
        use sophia::api::triple::Triple;

        let mut schema = schema_with_prefixes();
        let mut legacy = ClassDefinition::new("LegacyClaim");
        legacy.deprecated = Some("use Claim instead".to_string());
        schema.classes.insert("LegacyClaim".to_string(), legacy);
        schema
            .classes
            .insert("Claim".to_string(), ClassDefinition::new("Claim"));
        let mut old_slot = SlotDefinition::new("old_refines");
        old_slot.deprecated = Some("use refines instead".to_string());
        schema.slots.insert("old_refines".to_string(), old_slot);
        schema
            .slots
            .insert("refines".to_string(), SlotDefinition::new("refines"));

        let graph = build_rdf_graph(&schema).unwrap();
        let owl_deprecated = format!("{OWL_NS}deprecated");

        // Collect the subjects carrying an `owl:deprecated` predicate.
        let deprecated_subjects: Vec<String> = graph
            .triples()
            .filter_map(|t| {
                let tr = t.unwrap();
                tr.p()
                    .iri()
                    .filter(|i| i.as_str() == owl_deprecated)
                    .and_then(|_| tr.s().iri().map(|i| i.as_str().to_string()))
            })
            .collect();

        assert!(
            deprecated_subjects
                .iter()
                .any(|s| s.ends_with("#LegacyClaim")),
            "expected owl:deprecated on the deprecated class; got {deprecated_subjects:?}"
        );
        assert!(
            deprecated_subjects
                .iter()
                .any(|s| s.ends_with("#old_refines")),
            "expected owl:deprecated on the deprecated slot; got {deprecated_subjects:?}"
        );
        assert!(
            !deprecated_subjects.iter().any(|s| s.ends_with("#Claim")),
            "undeprecated class must not be marked owl:deprecated; got {deprecated_subjects:?}"
        );
        assert!(
            !deprecated_subjects.iter().any(|s| s.ends_with("#refines")),
            "undeprecated slot must not be marked owl:deprecated; got {deprecated_subjects:?}"
        );

        // The object is the boolean literal `true` typed xsd:boolean.
        let has_true_object = graph.triples().any(|t| {
            let tr = t.unwrap();
            tr.p().iri().is_some_and(|i| i.as_str() == owl_deprecated)
                && tr.o().lexical_form().is_some_and(|l| l == "true")
        });
        assert!(
            has_true_object,
            "owl:deprecated object must be the literal `true`"
        );
    }

    #[test]
    fn build_rdf_graph_emits_alt_label_and_see_also() {
        // A class or slot with `aliases:` emits one `skos:altLabel`
        // literal per alias on its IRI, and `see_also:` emits one
        // `rdfs:seeAlso` IRI per reference (CURIE-expanded against the
        // schema's prefixes). Elements with neither emit no such triples.
        use sophia::api::term::Term;
        use sophia::api::triple::Triple;

        let mut schema = schema_with_prefixes();
        let mut claim = ClassDefinition::new("Claim");
        claim.aliases = vec!["Assertion".to_string(), "Statement".to_string()];
        claim.see_also = vec!["cco:ont00000005".to_string()];
        schema.classes.insert("Claim".to_string(), claim);
        schema
            .classes
            .insert("Bare".to_string(), ClassDefinition::new("Bare"));
        let mut refines = SlotDefinition::new("refines");
        refines.aliases = vec!["sharpens".to_string()];
        refines.see_also = vec!["obo:BFO_0000015".to_string()];
        schema.slots.insert("refines".to_string(), refines);
        schema
            .slots
            .insert("plain".to_string(), SlotDefinition::new("plain"));

        let graph = build_rdf_graph(&schema).unwrap();
        let alt_label = format!("{SKOS_NS}altLabel");
        let see_also_iri = "http://www.w3.org/2000/01/rdf-schema#seeAlso";

        // `(subject, object-lexical)` pairs for skos:altLabel triples.
        let alt_labels: Vec<(String, String)> = graph
            .triples()
            .filter_map(|t| {
                let tr = t.unwrap();
                if tr.p().iri().is_some_and(|i| i.as_str() == alt_label) {
                    Some((
                        tr.s().iri()?.as_str().to_string(),
                        tr.o().lexical_form()?.to_string(),
                    ))
                } else {
                    None
                }
            })
            .collect();
        assert!(
            alt_labels
                .iter()
                .any(|(s, o)| s.ends_with("#Claim") && o == "Assertion"),
            "expected skos:altLabel `Assertion` on the class; got {alt_labels:?}"
        );
        assert!(
            alt_labels
                .iter()
                .any(|(s, o)| s.ends_with("#Claim") && o == "Statement"),
            "expected both class aliases as skos:altLabel; got {alt_labels:?}"
        );
        assert!(
            alt_labels
                .iter()
                .any(|(s, o)| s.ends_with("#refines") && o == "sharpens"),
            "expected skos:altLabel `sharpens` on the slot; got {alt_labels:?}"
        );

        // `(subject, object-IRI)` pairs for rdfs:seeAlso triples.
        let see_also_links: Vec<(String, String)> = graph
            .triples()
            .filter_map(|t| {
                let tr = t.unwrap();
                if tr.p().iri().is_some_and(|i| i.as_str() == see_also_iri) {
                    Some((
                        tr.s().iri()?.as_str().to_string(),
                        tr.o().iri()?.as_str().to_string(),
                    ))
                } else {
                    None
                }
            })
            .collect();
        assert!(
            see_also_links.iter().any(|(s, o)| s.ends_with("#Claim")
                && o == "https://www.commoncoreontologies.org/ont00000005"),
            "expected rdfs:seeAlso with the expanded CURIE on the class; got {see_also_links:?}"
        );
        assert!(
            see_also_links.iter().any(|(s, o)| s.ends_with("#refines")
                && o == "http://purl.obolibrary.org/obo/BFO_0000015"),
            "expected rdfs:seeAlso with the expanded CURIE on the slot; got {see_also_links:?}"
        );

        // Elements with neither field emit no editorial cross-references.
        assert!(
            !alt_labels.iter().any(|(s, _)| s.ends_with("#Bare"))
                && !see_also_links.iter().any(|(s, _)| s.ends_with("#Bare")),
            "a class with neither field must emit no altLabel/seeAlso"
        );
        assert!(
            !alt_labels.iter().any(|(s, _)| s.ends_with("#plain"))
                && !see_also_links.iter().any(|(s, _)| s.ends_with("#plain")),
            "a slot with neither field must emit no altLabel/seeAlso"
        );
    }

    #[test]
    fn build_rdf_graph_emits_rdfs_subclass_of_for_external_subclass_of() {
        // External `subclass_of:` grounding is the LinkML mechanism for
        // declaring `rdfs:subClassOf` to an upstream ontology class
        // (BFO/CCO/IAO). Without an explicit emit step the IR field
        // is silently dropped from RDF — the schema looks like an
        // isolated graph in the upstream sense even though the author
        // declared a grounding.
        use sophia::api::term::Term;
        use sophia::api::triple::Triple;

        let mut schema = schema_with_prefixes();
        let mut act = ClassDefinition::new("Act");
        act.subclass_of = Some("cco:ont00000005".into());
        schema.classes.insert("Act".to_string(), act);

        let graph = build_rdf_graph(&schema).unwrap();

        let target_iri = "https://www.commoncoreontologies.org/ont00000005";
        let subclass_of_iri = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
        let has_external_subclass = graph.triples().any(|t| {
            let triple = t.unwrap();
            triple
                .p()
                .iri()
                .is_some_and(|i| i.as_str() == subclass_of_iri)
                && triple.o().iri().is_some_and(|i| i.as_str() == target_iri)
        });
        assert!(
            has_external_subclass,
            "expected rdfs:subClassOf <cco:ont00000005> triple for external grounding"
        );
    }

    /// A rule condition that tests the value citing a record, at a slot
    /// whose records are stated as IRIs, has no SHACL form: the IRI does
    /// not spell that value, and a record's IRI depends on the dataset it
    /// is in. Such a rule is skipped and reported, not written as a
    /// condition that always or never holds.
    #[test]
    fn a_rule_testing_the_value_citing_a_record_is_skipped() {
        let (schema, _) = abox(
            "id: https://example.org/u
name: u
default_range: string
classes:
  Crate:
    attributes:
      id: {identifier: true}
  Parcel:
    attributes:
      id: {identifier: true}
      boxed: {range: Crate, any_of: [{range: integer}, {range: string}]}
      plain: {range: Crate}
      note: {}
    rules:
      - title: branch equals
        preconditions: {slot_conditions: {boxed: {any_of: [{range: string, equals_string: c1}]}}}
        postconditions: {slot_conditions: {note: {required: true}}}
      - title: range equals
        preconditions: {slot_conditions: {plain: {equals_string: c1}}}
        postconditions: {slot_conditions: {note: {required: true}}}
      - title: pattern after
        preconditions: {slot_conditions: {note: {equals_string: x}}}
        postconditions: {slot_conditions: {plain: {pattern: '^c'}}}
      - title: branch bound
        preconditions: {slot_conditions: {boxed: {any_of: [{range: integer, maximum_value: 5}]}}}
        postconditions: {slot_conditions: {note: {required: true}}}
      - title: presence
        preconditions: {slot_conditions: {plain: {value_presence: PRESENT}}}
        postconditions: {slot_conditions: {note: {required: true}}}
",
            "",
        );
        let skipped: Vec<String> = shacl_skipped_rules(&schema)
            .into_iter()
            .map(|s| format!("{}: {}", s.rule, s.reason))
            .collect();
        assert_eq!(
            skipped,
            [
                "branch equals: tests the value citing a record at slot `boxed`, \
                 whose records the shapes state as IRIs",
                "range equals: tests the value citing a record at slot `plain`, \
                 whose records the shapes state as IRIs",
                "pattern after: tests the value citing a record at slot `plain`, \
                 whose records the shapes state as IRIs",
                "branch bound: tests the value citing a record at slot `boxed`, \
                 whose records the shapes state as IRIs",
            ],
            "a condition on whether the slot has a record at all stays"
        );
    }

    /// Slots ranged on custom types, with one record whose values conform
    /// and one whose values the stated XSD datatype cannot hold.
    const CUSTOM_TYPES: (&str, &str) = (
        "id: https://example.org/t
name: t
prefixes:
  t: https://example.org/t/
default_prefix: t
default_range: string
types:
  Zip: {typeof: string, pattern: '^[0-9]{5}$'}
  LocalZip: {typeof: Zip, pattern: '^9'}
  PlainZip: {typeof: Zip}
  Tally: {typeof: integer, uri: xsd:nonNegativeInteger}
  Code: {typeof: string, uri: t:Code}
  Count: {typeof: Tally, uri: t:Count}
  Year: {typeof: integer, uri: xsd:gYear}
  Quotient: {typeof: double, uri: t:Quotient}
  Moment: {typeof: string, uri: xsd:dateTime}
  Port: {typeof: integer, pattern: '^[0-9]{4}$'}
  Stamp: {typeof: string}
  Small: {typeof: integer, minimum_value: 1, maximum_value: 10}
  Wider: {typeof: Small, maximum_value: 20}
  Counted: {uri: t:Counted, base: int}
  Spelled: {uri: xsd:integer, base: str}
classes:
  Box:
    tree_root: true
    attributes:
      widgets: {range: Widget, multivalued: true, inlined_as_list: true}
  Widget:
    attributes:
      id: {identifier: true}
      zip: {range: Zip}
      local: {range: LocalZip}
      plain: {range: PlainZip}
      tally: {range: Tally}
      code: {range: Code}
      ones: {range: Zip, pattern: '^1'}
      count: {range: Count}
      year: {range: Year}
      ratio: {range: Quotient, minimum_value: 0, maximum_value: 1}
      moment: {range: Moment}
      port: {range: Port}
      gated: {range: integer, any_of: [{pattern: '^9'}, {pattern: '^1'}]}
      dated: {any_of: [{range: Stamp, any_of: [{range: decimal}, {range: date}]}]}
      small: {range: Small}
      wider: {range: Wider}
      raised: {range: Small, maximum_value: 20}
      either: {any_of: [{range: Small}, {range: date}]}
      measure: {any_of: [{range: Small}, {range: decimal}]}
      counted: {range: Counted}
      spelled: {range: Spelled}
",
        "widgets:
  - {id: w1, zip: '12345', local: '91234', plain: '12345', tally: 5, code: c-1, ones: '12345',
     count: 3, year: 2024, ratio: 0.5, moment: '2024-01-01T00:00:00', port: 80,
     dated: '2024-01-01', measure: 5, counted: 7, spelled: '7'}
  - {id: w2, tally: -1, moment: tomorrow, measure: 11, spelled: abc}
",
    );

    /// A record's literals at its custom-typed slots, read from the
    /// N-Triples as written: a store may canonicalize a derived XSD
    /// datatype to the one it derives from.
    fn custom_typed_literals<'g>(graph: &'g str, record: &str) -> Vec<&'g str> {
        let subject = format!("<https://example.org/t/{record}>\t<https://example.org/t/");
        let mut literals: Vec<&str> = graph
            .lines()
            .filter_map(|line| line.strip_prefix(subject.as_str()))
            .filter(|line| line.contains('"') && !line.starts_with("id>"))
            .collect();
        literals.sort_unstable();
        literals
    }

    /// A custom type is an `rdfs:Datatype` at its IRI, equal to the XSD
    /// datatype its values are literals of, restricted by the facets
    /// `verify` reads of it: its nearest pattern where OWL lets the
    /// datatype take one, and its nearest bounds where it is a number, each
    /// a literal of the datatype (of `xsd:decimal` where the datatype cannot
    /// hold it). A slot ranged on it ranges there. A type minting a class's
    /// IRI is left undeclared, since OWL lets no IRI be both, and its slot
    /// ranges at the XSD datatype; a type named as LinkML's own is LinkML's.
    #[test]
    fn a_custom_type_is_an_owl_datatype_and_its_slot_ranges_there() {
        let t = "https://example.org/t/";
        let xsd = XSD_NS;
        let owl = OWL_NS;
        let restriction = |facet: &str| {
            format!(
                "OPTIONAL {{ ?e <{owl}withRestrictions>/<{RDF_NS}rest>*/<{RDF_NS}first>/<{xsd}{facet}> ?{facet} }}"
            )
        };
        let bound = |facet: &str| {
            format!(
                "COALESCE(CONCAT(STR(?{facet}), \"^^\", STRAFTER(STR(DATATYPE(?{facet})), \"{xsd}\")), \"-\")"
            )
        };
        let datatypes_query = format!(
            "SELECT ?v WHERE {{ ?d a <{RDFS_NS}Datatype> ; <{owl}equivalentClass> ?e \
             FILTER(STRSTARTS(STR(?d), \"{t}\")) \
             OPTIONAL {{ ?e <{owl}onDatatype> ?on }} {} {} {} \
             BIND(CONCAT(STRAFTER(STR(?d), \"{t}\"), \" \", \
                  STRAFTER(STR(COALESCE(?on, ?e)), \"{xsd}\"), \" \", \
                  IF(isBlank(?e), \"restricted\", \"equal\"), \" \", \
                  COALESCE(?pattern, \"-\"), \" \", {}, \" \", {}) AS ?v) }}",
            restriction("pattern"),
            restriction("minInclusive"),
            restriction("maxInclusive"),
            bound("minInclusive"),
            bound("maxInclusive"),
        );
        let ranges_query = format!(
            "SELECT ?v WHERE {{ ?p a <{owl}DatatypeProperty> ; <{RDFS_NS}range> ?r \
             FILTER(STRSTARTS(STR(?p), \"{t}\")) \
             BIND(CONCAT(STRAFTER(STR(?p), \"{t}\"), \" \", \
                  REPLACE(REPLACE(STR(?r), \"{t}\", \"\"), \"{xsd}\", \"xsd:\")) AS ?v) }}"
        );

        let (schema, set) = abox(CUSTOM_TYPES.0, CUSTOM_TYPES.1);
        let store = oracle::load(
            oxigraph::io::RdfFormat::NTriples,
            &ntriples(&schema, set, None),
        );
        assert_eq!(
            oracle::select(&store, &datatypes_query),
            [
                "Code string equal - - -",
                "Count nonNegativeInteger equal - - -",
                "Counted integer equal - - -",
                "LocalZip string restricted 9.* - -",
                "Moment dateTime equal - - -",
                "PlainZip string restricted [0-9]{5} - -",
                "Port integer equal - - -",
                "Quotient double equal - - -",
                "Small integer restricted - 1^^integer 10^^integer",
                "Spelled integer equal - - -",
                "Stamp string equal - - -",
                "Tally nonNegativeInteger equal - - -",
                "Wider integer restricted - 1^^integer 20^^integer",
                "Year integer equal - - -",
                "Zip string restricted [0-9]{5} - -",
            ],
            "each type is declared once, equal to its literals' datatype as `verify` and \
             the shapes restrict it"
        );
        assert_eq!(
            oracle::select(&store, &ranges_query),
            [
                "code Code",
                "count Count",
                "counted Counted",
                "gated xsd:integer",
                "id xsd:string",
                "local LocalZip",
                "moment Moment",
                "ones Zip",
                "plain PlainZip",
                "port Port",
                "raised Small",
                "ratio Quotient",
                "small Small",
                "spelled Spelled",
                "tally Tally",
                "wider Wider",
                "year Year",
                "zip Zip",
            ],
            "a slot ranged on a custom type ranges at the type's datatype"
        );

        let (edges, set) = abox(
            "id: https://example.org/t
name: t
prefixes:
  t: https://example.org/t/
  rdf: http://www.w3.org/1999/02/22-rdf-syntax-ns#
default_prefix: t
default_range: string
types:
  string: {uri: xsd:string, base: str}
  Punned: {typeof: double, uri: t:Ratio}
  Tagged: {typeof: string, uri: rdf:langString}
  Lookahead: {typeof: string, pattern: '^(?=a)'}
  Lettered: {typeof: string, minimum_value: 1, maximum_value: 9}
  Flag: {typeof: boolean, minimum_value: 0}
  Half: {typeof: integer, minimum_value: 0.5}
  Unit: {typeof: double, minimum_value: 0, maximum_value: 1}
  Link: {typeof: uri, pattern: '^https:'}
  Tally: {typeof: integer, uri: xsd:nonNegativeInteger, minimum_value: 1}
classes:
  Ratio:
    attributes:
      size: {range: Punned}
      label: {range: string}
",
            "{}",
        );
        let written = ntriples(&edges, set, None);
        let store = oracle::load(oxigraph::io::RdfFormat::NTriples, &written);
        assert!(
            written.contains(&format!(
                "<{xsd}minInclusive>\t\"1\"^^<{xsd}nonNegativeInteger>"
            )),
            "a bound under a narrower XSD datatype is a literal of it, which the store \
             reads as the datatype it derives from:\n{written}"
        );
        assert_eq!(
            oracle::select(&store, &datatypes_query),
            [
                "Flag boolean equal - - -",
                "Half integer restricted - 0.5^^decimal -",
                "Lettered string equal - - -",
                "Link anyURI restricted https:.* - -",
                "Lookahead string equal - - -",
                "Tagged string equal - - -",
                "Tally nonNegativeInteger restricted - 1^^integer -",
                "Unit double restricted - 0^^double 1^^double",
            ],
            "a bound binds numbers alone, as a literal of the type's datatype; a pattern \
             binds text, `uri` too, in XSD's anchored form where it has one; a type at a \
             term of RDF is declared at its own name; a type minting a class's IRI, or \
             named as LinkML's own, declares no datatype"
        );
        assert!(
            !written.contains("<http://www.w3.org/1999/02/22-rdf-syntax-ns#langString> <"),
            "a term of RDF is RDF's to define:\n{written}"
        );
        let writers: [Box<dyn Writer>; 4] = [
            Box::new(crate::owl_writer::OwlWriter::new()),
            Box::new(JsonLdWriter::new()),
            Box::new(RdfXmlWriter::new()),
            Box::new(NTriplesWriter::new()),
        ];
        for writer in writers {
            assert_eq!(
                writer.projection_gaps(&edges),
                [
                    "type `Lookahead`'s pattern `^(?=a)` has no XSD form, so its OWL datatype \
                     states no pattern; `verify` and the SHACL shapes still check it"
                ],
                "every RDF writer reports a pattern the OWL cannot state ({})",
                writer.format_id()
            );
        }
        assert_eq!(
            oracle::select(&store, &ranges_query),
            ["label xsd:string", "size xsd:double"],
            "a slot on a type with no datatype ranges at the XSD datatype"
        );
    }

    /// The shape's datatype is the nearest `uri` up the type's `typeof`
    /// chain that names an XSD datatype, else the base primitive's, and its
    /// pattern the nearest one, the slot's own first, where the values are
    /// text.
    #[test]
    fn a_custom_typed_slot_is_shaped_as_its_type() {
        let (schema, set) = abox(CUSTOM_TYPES.0, CUSTOM_TYPES.1);
        let graph = ntriples(&schema, set, None);
        let (store, _) = with_shapes(&schema, &graph);
        let t = "https://example.org/t/";
        let xsd = XSD_NS;
        assert_eq!(
            oracle::select(
                &store,
                &format!(
                    "SELECT ?v WHERE {{ <{t}Widget> <{SH_NS}property> ?s . ?s <{SH_NS}path> ?p . \
                     FILTER(?p != <{t}id>) \
                     OPTIONAL {{ ?s <{SH_NS}datatype> ?d }} \
                     OPTIONAL {{ ?s <{SH_NS}pattern> ?x }} \
                     BIND(CONCAT(STRAFTER(STR(?p), \"{t}\"), \" \", COALESCE(STR(?d), \"-\"), \
                          \" \", COALESCE(?x, \"-\")) AS ?v) }}"
                )
            ),
            [
                format!("code {xsd}string -"),
                format!("count {xsd}nonNegativeInteger -"),
                format!("counted {xsd}integer -"),
                "dated - -".to_string(),
                "either - -".to_string(),
                format!("gated {xsd}integer -"),
                format!("local {xsd}string ^9"),
                "measure - -".to_string(),
                format!("moment {xsd}dateTime -"),
                format!("ones {xsd}string ^1"),
                format!("plain {xsd}string ^[0-9]{{5}}$"),
                format!("port {xsd}integer -"),
                format!("raised {xsd}integer -"),
                format!("ratio {xsd}double -"),
                format!("small {xsd}integer -"),
                format!("spelled {xsd}integer -"),
                format!("tally {xsd}nonNegativeInteger -"),
                format!("wider {xsd}integer -"),
                format!("year {xsd}integer -"),
                format!("zip {xsd}string ^[0-9]{{5}}$"),
            ],
            "a `uri` types a shape only where it names an XSD datatype a value can be \
             checked against, and a pattern is stated once and only of text"
        );
        assert!(
            oracle::ask(
                &store,
                &format!(
                    "ASK {{ <{t}Widget> <{SH_NS}property> ?s . ?s <{SH_NS}path> <{t}ratio> ; \
                     <{SH_NS}minInclusive> ?least ; <{SH_NS}maxInclusive> ?most . \
                     <{t}w1> <{t}ratio> ?v FILTER(?least <= ?v && ?v <= ?most) }}"
                )
            ),
            "the bound a shape states can be ordered against the record's value"
        );
        // A pattern at the slot's shape or at any member of its `sh:or`.
        let states_a_pattern = |store: &oxigraph::store::Store, slot: &str| {
            oracle::ask(
                store,
                &format!(
                    "ASK {{ ?s <{SH_NS}path> <{t}{slot}> . \
                     ?s (<{SH_NS}or>/<{RDF_NS}rest>*/<{RDF_NS}first>)* ?m . \
                     ?m <{SH_NS}pattern> ?x }}"
                ),
            )
        };
        assert!(
            !states_a_pattern(&store, "gated"),
            "a branch under a slot whose values are numbers states no pattern either"
        );
        let (defaulted, _) = abox(
            "id: https://example.org/t
name: t
prefixes:
  t: https://example.org/t/
default_prefix: t
default_range: Zip
types:
  Zip: {typeof: string, pattern: '^[0-9]{5}$'}
classes:
  Widget:
    attributes:
      id: {identifier: true, range: string}
      zip: {}
      beside_union: {any_of: [{range: string}, {range: integer}]}
      nested_kind: {any_of: [{range: Zip, any_of: [{range: integer}, {range: string}]}]}
    slot_usage:
      beside_union: {range: Zip}
",
            "{}",
        );
        let shapes = oracle::load(oxigraph::io::RdfFormat::Turtle, &shapes_turtle(&defaulted));
        assert!(
            states_a_pattern(&shapes, "zip"),
            "a slot that takes the default range takes its type's pattern"
        );
        assert!(
            !states_a_pattern(&shapes, "beside_union"),
            "a default range restated beside a union brings no pattern of its type"
        );
        assert!(
            states_a_pattern(&shapes, "nested_kind")
                && !oracle::ask(
                    &shapes,
                    &format!(
                        "ASK {{ ?s <{SH_NS}path> <{t}nested_kind> . \
                         ?s <{SH_NS}or>/<{RDF_NS}rest>*/<{RDF_NS}first> ?m . \
                         ?m <{SH_NS}datatype> ?d }}"
                    ),
                ),
            "a branch naming the default range beside its own union takes the type's \
             pattern but not its datatype"
        );
    }

    #[test]
    fn a_custom_type_s_bounds_are_stated_unless_a_nearer_one_replaces_them() {
        let (schema, _) = abox(CUSTOM_TYPES.0, "{}");
        let shapes = oracle::load(oxigraph::io::RdfFormat::Turtle, &shapes_turtle(&schema));
        let t = "https://example.org/t/";
        let xsd = XSD_NS;
        assert_eq!(
            oracle::select(
                &shapes,
                &format!(
                    "SELECT ?v WHERE {{ <{t}Widget> <{SH_NS}property> ?s . ?s <{SH_NS}path> ?p . \
                     ?s (<{SH_NS}or>/<{RDF_NS}rest>*/<{RDF_NS}first>)* ?m . \
                     OPTIONAL {{ ?m <{SH_NS}minInclusive> ?lo }} \
                     OPTIONAL {{ ?m <{SH_NS}maxInclusive> ?hi }} \
                     FILTER(BOUND(?lo) || BOUND(?hi)) \
                     BIND(CONCAT(STRAFTER(STR(?p), \"{t}\"), \" \", \
                          IF(?m = ?s, \"shape\", \"member\"), \" \", \
                          COALESCE(STR(<{xsd}integer>(?lo)), \"-\"), \" \", \
                          COALESCE(STR(<{xsd}integer>(?hi)), \"-\")) AS ?v) }}"
                )
            ),
            [
                "either member 1 10",
                "measure member 1 10",
                "raised shape 1 20",
                "ratio shape 0 1",
                "small shape 1 10",
                "wider shape 1 20",
            ],
            "a slot's shape, or the member of its union naming the type, states each \
             bound the nearest declaration states: the slot's, then each type up the chain"
        );
    }

    #[test]
    fn a_custom_typed_value_is_a_literal_of_its_type_s_xsd_datatype() {
        let (schema, set) = abox(CUSTOM_TYPES.0, CUSTOM_TYPES.1);
        let graph = ntriples(&schema, set, None);
        let xsd = XSD_NS;
        assert_eq!(
            custom_typed_literals(&graph, "w1"),
            [
                "code>\t\"c-1\"\t.".to_string(),
                format!("count>\t\"3\"^^<{xsd}nonNegativeInteger>\t."),
                format!("counted>\t\"7\"^^<{xsd}integer>\t."),
                "dated>\t\"2024-01-01\"\t.".to_string(),
                "local>\t\"91234\"\t.".to_string(),
                format!("measure>\t\"5\"^^<{xsd}integer>\t."),
                format!("moment>\t\"2024-01-01T00:00:00\"^^<{xsd}dateTime>\t."),
                "ones>\t\"12345\"\t.".to_string(),
                "plain>\t\"12345\"\t.".to_string(),
                format!("port>\t\"80\"^^<{xsd}integer>\t."),
                format!("ratio>\t\"0.5\"^^<{xsd}double>\t."),
                format!("spelled>\t\"7\"^^<{xsd}integer>\t."),
                format!("tally>\t\"5\"^^<{xsd}nonNegativeInteger>\t."),
                format!("year>\t\"2024\"^^<{xsd}integer>\t."),
                "zip>\t\"12345\"\t.".to_string(),
            ],
            "a value is a literal of the XSD datatype its type states, else its primitive's"
        );
        assert_eq!(
            custom_typed_literals(&graph, "w2"),
            [
                format!("measure>\t\"11\"^^<{xsd}decimal>\t."),
                "moment>\t\"tomorrow\"\t.".to_string(),
                "spelled>\t\"abc\"\t.".to_string(),
                format!("tally>\t\"-1\"^^<{xsd}integer>\t."),
            ],
            "a value the stated datatype cannot hold stays as authored, and a union \
             value takes the first branch whose type's bounds it meets"
        );
    }
}
