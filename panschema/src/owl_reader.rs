//! OWL/Turtle Reader
//!
//! Reads OWL ontologies in Turtle format and converts them to LinkML IR.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use sophia::api::graph::Graph;
use sophia::api::ns::{Namespace, rdf, rdfs};
use sophia::api::prelude::*;
use sophia::api::term::SimpleTerm;
use sophia::inmem::graph::FastGraph;
use sophia::iri::resolve::BaseIriRef;
use sophia::turtle::parser::turtle;

use crate::io::{IoError, IoResult, Reader};
use crate::linkml::{ClassDefinition, SchemaDefinition, SlotDefinition};
use crate::linkml_resolve::permissible_value_key;
use crate::owl_model::{
    Annotations, OntologyClass, OntologyIndividual, OntologyMetadata, OntologyProperty,
    PropertyCharacteristics, PropertyType, PropertyValue,
};

/// The schema annotation that records which format a schema was read from,
/// and its value for this reader.
const SOURCE_FORMAT_KEY: &str = "panschema:source_format";
const OWL_SOURCE_FORMAT: &str = "owl";

/// Why a datatype whose definition has no shape panschema writes is not
/// read as a type.
const UNREAD_DATATYPE: &str = "it is not one XSD datatype, alone or restricted by facets";

/// Whether `schema` was read from OWL, where a slot not marked multivalued
/// has not been stated single-valued: the reader does not read
/// `owl:FunctionalProperty`.
pub(crate) fn was_read_from_owl(schema: &SchemaDefinition) -> bool {
    schema.annotations.get_str(SOURCE_FORMAT_KEY) == Some(OWL_SOURCE_FORMAT)
}

/// OWL namespace
use crate::primitives::{OWL_NS, RDF_NS, RDFS_NS};

/// SKOS namespace
const SKOS_NS: &str = "http://www.w3.org/2004/02/skos/core#";

/// Collect every literal object for a (subject, predicate) pair.
fn collect_literal_values<T: Term>(
    graph: &FastGraph,
    subject: &SimpleTerm,
    predicate: T,
) -> Vec<String> {
    graph
        .triples_matching([subject], [predicate], Any)
        .filter_map(Result::ok)
        .filter_map(|t| t.o().lexical_form().map(|l| l.to_string()))
        .collect()
}

/// Collect every IRI object for a (subject, predicate) pair.
fn collect_iri_values<T: Term>(
    graph: &FastGraph,
    subject: &SimpleTerm,
    predicate: T,
) -> Vec<String> {
    graph
        .triples_matching([subject], [predicate], Any)
        .filter_map(Result::ok)
        .filter_map(|t| t.o().iri().map(|i| i.to_string()))
        .collect()
}

/// True when `subject owl:deprecated true` is asserted.
fn read_deprecated(graph: &FastGraph, subject: &SimpleTerm, owl: &Namespace<&str>) -> bool {
    let Ok(owl_deprecated) = owl.get("deprecated") else {
        return false;
    };
    graph
        .triples_matching([subject], [owl_deprecated], Any)
        .filter_map(Result::ok)
        .any(|t| {
            t.o()
                .lexical_form()
                .is_some_and(|l| l == "true" || l == "1")
        })
}

/// Read the SKOS / editorial cross-references the writer emits onto a
/// class or property IRI: `owl:deprecated`, `skos:altLabel`,
/// `rdfs:seeAlso`, and the five SKOS mapping predicates.
fn read_annotations(graph: &FastGraph, subject: &SimpleTerm, owl: &Namespace<&str>) -> Annotations {
    let skos = Namespace::new_unchecked(SKOS_NS);
    let mapping_iris = |name: &str| {
        skos.get(name)
            .map(|p| {
                let p: SimpleTerm = p.into_term();
                collect_iri_values(graph, subject, &p)
            })
            .unwrap_or_default()
    };
    let aliases = skos
        .get("altLabel")
        .map(|p| {
            let p: SimpleTerm = p.into_term();
            collect_literal_values(graph, subject, &p)
        })
        .unwrap_or_default();

    Annotations {
        deprecated: read_deprecated(graph, subject, owl),
        aliases,
        see_also: collect_iri_values(graph, subject, rdfs::seeAlso),
        exact_mappings: mapping_iris("exactMatch"),
        close_mappings: mapping_iris("closeMatch"),
        related_mappings: mapping_iris("relatedMatch"),
        narrow_mappings: mapping_iris("narrowMatch"),
        broad_mappings: mapping_iris("broadMatch"),
    }
}

/// Read the OWL relationship characteristics asserted on a property via
/// `rdf:type owl:<Name>Property`.
fn read_characteristics(
    graph: &FastGraph,
    subject: &SimpleTerm,
    owl: &Namespace<&str>,
) -> PropertyCharacteristics {
    let has_type = |name: &str| {
        owl.get(name)
            .map(|ty| {
                let ty: SimpleTerm = ty.into_term();
                graph
                    .triples_matching([subject], [rdf::type_], [&ty])
                    .filter_map(Result::ok)
                    .next()
                    .is_some()
            })
            .unwrap_or(false)
    };
    PropertyCharacteristics {
        symmetric: has_type("SymmetricProperty"),
        asymmetric: has_type("AsymmetricProperty"),
        reflexive: has_type("ReflexiveProperty"),
        irreflexive: has_type("IrreflexiveProperty"),
        transitive: has_type("TransitiveProperty"),
    }
}

/// The objects of every triple with `subject` and `predicate`.
fn objects(
    graph: &FastGraph,
    subject: &SimpleTerm<'_>,
    predicate: impl Term,
) -> Vec<SimpleTerm<'static>> {
    graph
        .triples_matching([subject], [predicate], Any)
        .filter_map(Result::ok)
        .map(|t| t.o().into_term::<SimpleTerm<'static>>())
        .collect()
}

/// `term`'s IRI, where it names an XSD datatype panschema can check a value
/// against.
fn checkable_xsd_iri(term: &SimpleTerm<'_>) -> Option<String> {
    term.iri()
        .map(|iri| iri.to_string())
        .filter(|iri| crate::primitives::primitive_of_xsd(iri).is_some())
}

/// The datatype `equivalent` defines, where it is one panschema writes: an
/// XSD datatype, or one restricted once each by `xsd:pattern` (of text)
/// and finite `xsd:minInclusive` and `xsd:maxInclusive` (of numbers). Else
/// why it is not.
fn read_restriction(
    graph: &FastGraph,
    equivalent: &SimpleTerm<'_>,
    owl: &Namespace<&str>,
) -> Result<crate::owl_model::DatatypeRestriction, &'static str> {
    const TWICE: &str = "it restricts one facet twice";
    if let Some(on_datatype) = checkable_xsd_iri(equivalent) {
        return Ok(crate::owl_model::DatatypeRestriction {
            on_datatype,
            ..Default::default()
        });
    }
    let only = |predicate: &str| -> Result<SimpleTerm<'static>, &'static str> {
        let predicate = owl.get(predicate).expect("an OWL term is a valid IRI");
        let [object] = objects(graph, equivalent, predicate)
            .try_into()
            .map_err(|_| UNREAD_DATATYPE)?;
        Ok(object)
    };
    let mut restriction = crate::owl_model::DatatypeRestriction {
        on_datatype: checkable_xsd_iri(&only("onDatatype")?).ok_or(UNREAD_DATATYPE)?,
        ..Default::default()
    };
    let numeric = crate::primitives::primitive_of_xsd(&restriction.on_datatype)
        .is_some_and(crate::primitives::is_numeric);
    for cell in list_items(graph, only("withRestrictions")?) {
        let facets: Vec<(String, String)> = graph
            .triples_matching([&cell], Any, Any)
            .filter_map(Result::ok)
            .filter_map(|t| Some((t.p().iri()?.to_string(), t.o().lexical_form()?.to_string())))
            .collect();
        let [(facet, value)] = facets.try_into().map_err(|_| UNREAD_DATATYPE)?;
        match facet.strip_prefix(crate::primitives::XSD_NS) {
            Some("pattern") => {
                if !crate::primitives::xsd_takes_pattern(&restriction.on_datatype) {
                    return Err("it restricts a datatype that is not text by a pattern");
                }
                let pattern = crate::primitives::linkml_pattern_of_xsd(&value)
                    .ok_or("its pattern uses XSD syntax LinkML's patterns have no form for")?;
                if restriction.pattern.replace(pattern).is_some() {
                    return Err(TWICE);
                }
            }
            Some(facet @ ("minInclusive" | "maxInclusive")) => {
                if !numeric {
                    return Err("it bounds a datatype that is not a number");
                }
                let bound = value
                    .parse::<f64>()
                    .ok()
                    .filter(|bound| bound.is_finite())
                    .ok_or("a bound is not a finite number")?;
                let held = if facet == "minInclusive" {
                    &mut restriction.minimum
                } else {
                    &mut restriction.maximum
                };
                if held.replace(bound).is_some() {
                    return Err(TWICE);
                }
            }
            _ => return Err("it restricts a facet other than a pattern and inclusive bounds"),
        }
    }
    Ok(restriction)
}

/// The items of the RDF list starting at `head`, in order, to its end or to
/// the first cell that has no item. A malformed graph can also form a
/// `rdf:rest` cycle, so every cell is remembered and a revisit ends the
/// walk: a hostile input must hang the reader no more than it extends a
/// list.
fn list_items(graph: &FastGraph, head: SimpleTerm<'_>) -> Vec<SimpleTerm<'static>> {
    use sophia::api::ns::rdf;
    let mut items = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut cell = head.into_term::<SimpleTerm<'static>>();
    loop {
        if !seen.insert(format!("{cell:?}")) {
            break;
        }
        let Some(first) = objects(graph, &cell, rdf::first).into_iter().next() else {
            break;
        };
        items.push(first);
        match objects(graph, &cell, rdf::rest).into_iter().next() {
            Some(n) if !Term::eq(&rdf::nil, n.borrow_term()) => cell = n,
            _ => break,
        }
    }
    items
}

/// Extract the local name (fragment or last path segment) from an IRI
pub fn extract_id_from_iri(iri: &str) -> String {
    // Try fragment first (after #)
    if let Some(pos) = iri.rfind('#') {
        return iri[pos + 1..].to_string();
    }
    // Fall back to last path segment (after /)
    if let Some(pos) = iri.rfind('/') {
        return iri[pos + 1..].to_string();
    }
    // Last resort: use the whole IRI
    iri.to_string()
}

/// The base a Turtle file's relative IRIs resolve against on the first pass,
/// before the ontology IRI is known. Nothing real lives under `.invalid`, so
/// an ontology IRI that starts with it was itself relative, which no base
/// can be found for.
const UNRESOLVED_BASE: &str = "http://relative.invalid/panschema/";

/// Parse the Turtle at `path` into a graph, resolving relative IRIs against
/// `base` unless the file declares its own.
fn parse_graph(path: &Path, base: &str) -> anyhow::Result<FastGraph> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let base = BaseIriRef::new(base.to_owned().into_boxed_str())
        .map_err(|e| anyhow::anyhow!("base IRI {base} is not valid: {e}"))?;
    let parser = turtle::TurtleParser::default().with_base(Some(base));

    // The dependency parser can panic on malformed input (fuzzing found
    // a debug assertion in sophia_turtle 0.10 doing exactly that), and
    // this reader's contract is that a malformed file is a returned
    // error whoever's code chokes on it. The catch is confined to the
    // parse of one just-opened file, so no shared state can be observed
    // mid-panic.
    let graph = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        parser.parse(reader).collect_triples()
    }))
    .map_err(|_| anyhow::anyhow!("Turtle parser crashed on malformed input"))??;
    Ok(graph)
}

/// Reader for OWL ontologies in Turtle (.ttl) format
pub struct OwlReader;

impl OwlReader {
    /// Create a new OWL reader
    pub fn new() -> Self {
        Self
    }

    /// Parse a Turtle file and extract ontology metadata.
    ///
    /// A file that declares no `@base` may still write relative IRIs;
    /// published ontologies do (the LinkML metamodel's OWL export has
    /// `bibo:status <testing>`). Turtle resolves them against the document's
    /// location, and a published ontology lives at its own IRI, so that is
    /// the base used here: the file is read once to find the ontology IRI,
    /// then read with that IRI as the base. The result is the same wherever
    /// the file sits on disk.
    pub fn parse_ontology(path: &Path) -> anyhow::Result<OntologyMetadata> {
        let owl = Namespace::new_unchecked(OWL_NS);
        let owl_ontology = owl.get("Ontology")?;
        let find_ontology = |graph: &FastGraph| -> anyhow::Result<SimpleTerm> {
            graph
                .triples_matching(Any, [rdf::type_], [owl_ontology])
                .filter_map(Result::ok)
                .map(|t| t.s().into_term::<SimpleTerm>())
                .next()
                .ok_or_else(|| anyhow::anyhow!("No owl:Ontology found in {}", path.display()))
        };
        let iri_of = |term: &SimpleTerm| -> anyhow::Result<String> {
            Ok(term
                .iri()
                .ok_or_else(|| anyhow::anyhow!("Ontology subject is not an IRI"))?
                .to_string())
        };

        let first_pass = parse_graph(path, UNRESOLVED_BASE)?;
        let iri = iri_of(&find_ontology(&first_pass)?)?;
        if iri.starts_with(UNRESOLVED_BASE) {
            anyhow::bail!(
                "{} gives its ontology a relative IRI and declares no @base to resolve it against",
                path.display()
            );
        }
        let graph = parse_graph(path, &iri)?;
        let ontology_iri = find_ontology(&graph)?;
        let iri = iri_of(&ontology_iri)?;

        // Helper to get a string literal for a predicate
        fn get_literal_value<T: Term>(
            graph: &FastGraph,
            subject: &SimpleTerm,
            predicate: T,
        ) -> Option<String> {
            graph
                .triples_matching([subject], [predicate], Any)
                .filter_map(Result::ok)
                .filter_map(|t| t.o().lexical_form().map(|l| l.to_string()))
                .next()
        }

        let owl_version_info = owl.get("versionInfo")?;

        let label = get_literal_value(&graph, &ontology_iri, rdfs::label);
        let comment = get_literal_value(&graph, &ontology_iri, rdfs::comment);
        let version = get_literal_value(&graph, &ontology_iri, owl_version_info);

        // Extract all owl:Class entities
        let owl_class = owl.get("Class")?;
        let owl_class_term: SimpleTerm = owl_class.into_term();
        let classes = Self::extract_classes(&graph, &owl_class_term, &owl)?;

        // Extract all properties
        let owl_object_property = owl.get("ObjectProperty")?;
        let owl_object_property_term: SimpleTerm = owl_object_property.into_term();
        let owl_datatype_property = owl.get("DatatypeProperty")?;
        let owl_datatype_property_term: SimpleTerm = owl_datatype_property.into_term();
        let owl_inverse_of = owl.get("inverseOf")?;
        let owl_inverse_of_term: SimpleTerm = owl_inverse_of.into_term();
        let properties = Self::extract_properties(
            &graph,
            &owl_object_property_term,
            &owl_datatype_property_term,
            &owl_inverse_of_term,
            &owl,
        )?;

        // Extract all owl:NamedIndividual entities
        let owl_named_individual = owl.get("NamedIndividual")?;
        let owl_named_individual_term: SimpleTerm = owl_named_individual.into_term();
        let individuals = Self::extract_individuals(&graph, &owl_named_individual_term)?;

        // A class closed by `owl:oneOf` is an enum, not a class: pull it
        // out of the class list, claim its value individuals, and carry it
        // separately. Done after both extractions so the enum can take
        // labels/comments straight off what was already read.
        let (classes, individuals, enums) = Self::extract_enums(&graph, classes, individuals, &owl);
        let datatypes = Self::extract_datatypes(&graph, &owl);

        Ok(OntologyMetadata {
            iri,
            label,
            comment,
            version,
            classes,
            properties,
            individuals,
            enums,
            datatypes,
        })
    }

    /// Every `rdfs:Datatype` the ontology defines outside RDF, RDFS, OWL,
    /// and XSD, with its definition where it is one panschema writes:
    /// equal to an XSD datatype, or to one restricted once each by
    /// `xsd:pattern` (of text) and finite `xsd:minInclusive` and
    /// `xsd:maxInclusive` (of numbers). Else why it is not.
    fn extract_datatypes(
        graph: &FastGraph,
        owl: &Namespace<&str>,
    ) -> Vec<crate::owl_model::OntologyDatatype> {
        use sophia::api::ns::rdf;
        let equivalent_class = owl
            .get("equivalentClass")
            .expect("owl:equivalentClass is a valid IRI");
        graph
            .triples_matching(Any, [rdf::type_], [rdfs::Datatype])
            .filter_map(Result::ok)
            .filter_map(|t| {
                let subject = t.s().into_term::<SimpleTerm<'static>>();
                let iri = subject.iri()?.to_string();
                (!crate::primitives::in_builtin_vocabulary(&iri)).then_some((subject, iri))
            })
            .map(|(subject, iri)| {
                let definition = match objects(graph, &subject, equivalent_class).as_slice() {
                    [equivalent] => read_restriction(graph, equivalent, owl),
                    _ => Err(UNREAD_DATATYPE),
                };
                crate::owl_model::OntologyDatatype {
                    id: extract_id_from_iri(&iri),
                    comment: collect_literal_values(graph, &subject, rdfs::comment)
                        .into_iter()
                        .next(),
                    annotations: read_annotations(graph, &subject, owl),
                    iri,
                    definition,
                }
            })
            .collect()
    }

    /// Split `owl:oneOf`-closed classes out of `classes` as enums, claiming
    /// their value individuals out of `individuals`. Classes without a
    /// `oneOf` pass through untouched, as do individuals of real classes.
    fn extract_enums(
        graph: &FastGraph,
        classes: Vec<OntologyClass>,
        individuals: Vec<OntologyIndividual>,
        owl: &Namespace<&str>,
    ) -> (
        Vec<OntologyClass>,
        Vec<OntologyIndividual>,
        Vec<crate::owl_model::OntologyEnum>,
    ) {
        let one_of = owl.get("oneOf").expect("owl:oneOf is a valid IRI");

        let mut enums = Vec::new();
        let mut enum_value_iris: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        let mut kept_classes = Vec::new();

        for class in classes {
            let class_term: SimpleTerm = sophia::api::term::IriRef::new_unchecked(
                sophia::api::MownStr::from(class.iri.as_str()),
            )
            .into_term();
            let head = graph
                .triples_matching([&class_term], [&one_of], Any)
                .filter_map(Result::ok)
                .map(|t| t.o().into_term::<SimpleTerm>())
                .next();
            let Some(head) = head else {
                kept_classes.push(class);
                continue;
            };
            let (mut value_iris, mut literals, mut unread) = (Vec::new(), Vec::new(), 0);
            for item in list_items(graph, head) {
                if let Some(iri) = item.iri() {
                    value_iris.push(iri.to_string());
                } else if let Some(text) = item.lexical_form() {
                    literals.push(text.to_string());
                } else {
                    unread += 1;
                }
            }
            let values = value_iris
                .iter()
                .map(|iri| {
                    // Labels/comments come from the already-extracted
                    // individuals when the value is one; an external
                    // `meaning:` IRI may not be, and stays bare.
                    let ind = individuals.iter().find(|i| &i.iri == iri);
                    crate::owl_model::OntologyEnumValue {
                        iri: iri.clone(),
                        label: ind.and_then(|i| i.label.clone()),
                        comment: ind.and_then(|i| i.comment.clone()),
                    }
                })
                .collect();
            enum_value_iris.extend(value_iris);
            enums.push(crate::owl_model::OntologyEnum {
                iri: class.iri,
                id: class.id,
                label: class.label,
                comment: class.comment,
                values,
                literals,
                unread,
            });
        }

        let kept_individuals = individuals
            .into_iter()
            .filter(|i| !enum_value_iris.contains(&i.iri))
            .collect();
        (kept_classes, kept_individuals, enums)
    }

    /// Extract all owl:Class entities from the graph
    fn extract_classes(
        graph: &FastGraph,
        owl_class: &SimpleTerm<'_>,
        owl: &Namespace<&str>,
    ) -> anyhow::Result<Vec<OntologyClass>> {
        // Helper to get a string literal for a predicate
        fn get_literal_value<T: Term>(
            graph: &FastGraph,
            subject: &SimpleTerm,
            predicate: T,
        ) -> Option<String> {
            graph
                .triples_matching([subject], [predicate], Any)
                .filter_map(Result::ok)
                .filter_map(|t| t.o().lexical_form().map(|l| l.to_string()))
                .next()
        }

        // Helper to get an IRI value for a predicate
        fn get_iri_value<T: Term>(
            graph: &FastGraph,
            subject: &SimpleTerm,
            predicate: T,
        ) -> Option<String> {
            graph
                .triples_matching([subject], [predicate], Any)
                .filter_map(Result::ok)
                .filter_map(|t| t.o().iri().map(|i| i.to_string()))
                .next()
        }

        // Find all subjects with rdf:type owl:Class
        let class_iris: Vec<SimpleTerm> = graph
            .triples_matching(Any, [rdf::type_], [owl_class])
            .filter_map(Result::ok)
            .map(|t| t.s().into_term::<SimpleTerm>())
            .collect();

        let mut classes = Vec::new();

        for class_iri in class_iris {
            // Skip blank nodes and non-IRI subjects
            let Some(iri) = class_iri.iri().map(|i| i.to_string()) else {
                continue;
            };

            // Skip built-in OWL classes
            if iri.starts_with(OWL_NS) {
                continue;
            }

            let id = extract_id_from_iri(&iri);
            let label = get_literal_value(graph, &class_iri, rdfs::label);
            let comment = get_literal_value(graph, &class_iri, rdfs::comment);
            let superclass_iri = get_iri_value(graph, &class_iri, rdfs::subClassOf);
            let annotations = read_annotations(graph, &class_iri, owl);

            classes.push(OntologyClass {
                iri,
                id,
                label,
                comment,
                superclass_iri,
                annotations,
            });
        }

        // Sort classes by label (or id if no label) for consistent ordering
        classes.sort_by(|a, b| Ord::cmp(a.display_label(), b.display_label()));

        Ok(classes)
    }

    /// Extract all owl:ObjectProperty and owl:DatatypeProperty entities from the graph
    fn extract_properties(
        graph: &FastGraph,
        owl_object_property: &SimpleTerm<'_>,
        owl_datatype_property: &SimpleTerm<'_>,
        owl_inverse_of: &SimpleTerm<'_>,
        owl: &Namespace<&str>,
    ) -> anyhow::Result<Vec<OntologyProperty>> {
        // Helper to get a string literal for a predicate
        fn get_literal_value<T: Term>(
            graph: &FastGraph,
            subject: &SimpleTerm,
            predicate: T,
        ) -> Option<String> {
            graph
                .triples_matching([subject], [predicate], Any)
                .filter_map(Result::ok)
                .filter_map(|t| t.o().lexical_form().map(|l| l.to_string()))
                .next()
        }

        // Helper to get an IRI value for a predicate
        fn get_iri_value<T: Term>(
            graph: &FastGraph,
            subject: &SimpleTerm,
            predicate: T,
        ) -> Option<String> {
            graph
                .triples_matching([subject], [predicate], Any)
                .filter_map(Result::ok)
                .filter_map(|t| t.o().iri().map(|i| i.to_string()))
                .next()
        }

        // All IRI objects for a predicate, sorted — so a multi-axiom read
        // is deterministic whatever the graph's iteration order.
        fn get_iri_values<T: Term>(
            graph: &FastGraph,
            subject: &SimpleTerm,
            predicate: T,
        ) -> Vec<String> {
            let mut values: Vec<String> = graph
                .triples_matching([subject], [predicate], Any)
                .filter_map(Result::ok)
                .filter_map(|t| t.o().iri().map(|i| i.to_string()))
                .collect();
            values.sort();
            values
        }

        let mut properties = Vec::new();

        // Extract object properties
        let object_prop_iris: Vec<SimpleTerm> = graph
            .triples_matching(Any, [rdf::type_], [owl_object_property])
            .filter_map(Result::ok)
            .map(|t| t.s().into_term::<SimpleTerm>())
            .collect();

        for prop_iri in object_prop_iris {
            let Some(iri) = prop_iri.iri().map(|i| i.to_string()) else {
                continue;
            };
            if iri.starts_with(OWL_NS) {
                continue;
            }

            let id = extract_id_from_iri(&iri);
            let label = get_literal_value(graph, &prop_iri, rdfs::label);
            let comment = get_literal_value(graph, &prop_iri, rdfs::comment);
            let domain_iri = get_iri_value(graph, &prop_iri, rdfs::domain);
            let range_iri = get_iri_value(graph, &prop_iri, rdfs::range);
            let inverse_of_iri = get_iri_value(graph, &prop_iri, owl_inverse_of);
            let sub_property_of_iris = get_iri_values(graph, &prop_iri, rdfs::subPropertyOf);
            let characteristics = read_characteristics(graph, &prop_iri, owl);
            let annotations = read_annotations(graph, &prop_iri, owl);

            properties.push(OntologyProperty {
                iri,
                id,
                label,
                comment,
                property_type: PropertyType::ObjectProperty,
                domain_iri,
                range_iri,
                inverse_of_iri,
                sub_property_of_iris,
                characteristics,
                annotations,
            });
        }

        // Extract datatype properties
        let datatype_prop_iris: Vec<SimpleTerm> = graph
            .triples_matching(Any, [rdf::type_], [owl_datatype_property])
            .filter_map(Result::ok)
            .map(|t| t.s().into_term::<SimpleTerm>())
            .collect();

        for prop_iri in datatype_prop_iris {
            let Some(iri) = prop_iri.iri().map(|i| i.to_string()) else {
                continue;
            };
            if iri.starts_with(OWL_NS) {
                continue;
            }

            let id = extract_id_from_iri(&iri);
            let label = get_literal_value(graph, &prop_iri, rdfs::label);
            let comment = get_literal_value(graph, &prop_iri, rdfs::comment);
            let domain_iri = get_iri_value(graph, &prop_iri, rdfs::domain);
            let range_iri = get_iri_value(graph, &prop_iri, rdfs::range);
            let sub_property_of_iris = get_iri_values(graph, &prop_iri, rdfs::subPropertyOf);
            let characteristics = read_characteristics(graph, &prop_iri, owl);
            let annotations = read_annotations(graph, &prop_iri, owl);

            properties.push(OntologyProperty {
                iri,
                id,
                label,
                comment,
                property_type: PropertyType::DatatypeProperty,
                domain_iri,
                range_iri,
                inverse_of_iri: None,
                sub_property_of_iris,
                characteristics,
                annotations,
            });
        }

        // Sort properties by label (or id if no label) for consistent ordering
        properties.sort_by(|a, b| Ord::cmp(a.display_label(), b.display_label()));

        Ok(properties)
    }

    /// Extract all owl:NamedIndividual entities from the graph
    fn extract_individuals(
        graph: &FastGraph,
        owl_named_individual: &SimpleTerm<'_>,
    ) -> anyhow::Result<Vec<OntologyIndividual>> {
        // Helper to get a string literal for a predicate
        fn get_literal_value<T: Term>(
            graph: &FastGraph,
            subject: &SimpleTerm,
            predicate: T,
        ) -> Option<String> {
            graph
                .triples_matching([subject], [predicate], Any)
                .filter_map(Result::ok)
                .filter_map(|t| t.o().lexical_form().map(|l| l.to_string()))
                .next()
        }

        // Find all subjects with rdf:type owl:NamedIndividual
        let ind_iris: Vec<SimpleTerm> = graph
            .triples_matching(Any, [rdf::type_], [owl_named_individual])
            .filter_map(Result::ok)
            .map(|t| t.s().into_term::<SimpleTerm>())
            .collect();

        let mut individuals = Vec::new();

        for ind_iri in ind_iris {
            // Skip blank nodes and non-IRI subjects
            let Some(iri) = ind_iri.iri().map(|i| i.to_string()) else {
                continue;
            };

            let id = extract_id_from_iri(&iri);
            let label = get_literal_value(graph, &ind_iri, rdfs::label);
            let comment = get_literal_value(graph, &ind_iri, rdfs::comment);

            // Extract type IRIs (excluding owl:NamedIndividual and OWL built-ins)
            let type_iris: Vec<String> = graph
                .triples_matching([&ind_iri], [rdf::type_], Any)
                .filter_map(Result::ok)
                .filter_map(|t| {
                    t.o().iri().map(|i| i.to_string()).filter(|iri_str| {
                        !iri_str.starts_with(OWL_NS) && !iri_str.starts_with(RDF_NS)
                    })
                })
                .collect();

            // Extract property values (all triples except metadata predicates)
            let mut property_values: Vec<PropertyValue> = graph
                .triples_matching([&ind_iri], Any, Any)
                .filter_map(Result::ok)
                .filter_map(|t| {
                    // Get the predicate IRI
                    let pred_iri = t.p().iri()?.to_string();

                    // Skip metadata predicates
                    if pred_iri.starts_with(RDF_NS) || pred_iri.starts_with(RDFS_NS) {
                        return None;
                    }

                    // Get the object value as a string: literal lexical form
                    // takes precedence; bare IRIs fall back to their string
                    // form. Anything else (blank nodes, triple terms, …) is
                    // skipped because there's no useful string projection.
                    let value = t
                        .o()
                        .lexical_form()
                        .map(|l| l.to_string())
                        .or_else(|| t.o().iri().map(|i| i.to_string()))?;

                    let property_id = extract_id_from_iri(&pred_iri);

                    // Look up the property's rdfs:label in the graph
                    let pred_term: SimpleTerm = SimpleTerm::Iri(
                        sophia::api::term::IriRef::new_unchecked(pred_iri.clone().into()),
                    );
                    let property_label = get_literal_value(graph, &pred_term, rdfs::label);

                    Some(PropertyValue {
                        property_id,
                        property_label,
                        value,
                    })
                })
                .collect();

            // Sort property values by property_id for consistent ordering
            property_values.sort_by(|a, b| a.property_id.cmp(&b.property_id));

            individuals.push(OntologyIndividual {
                iri,
                id,
                label,
                comment,
                type_iris,
                property_values,
            });
        }

        // Sort individuals by display_label for consistent ordering
        individuals.sort_by(|a, b| Ord::cmp(a.display_label(), b.display_label()));

        Ok(individuals)
    }

    /// Map OntologyMetadata to LinkML SchemaDefinition
    fn map_to_linkml(metadata: &OntologyMetadata, warnings: &mut Vec<String>) -> SchemaDefinition {
        let mut schema = SchemaDefinition::new(extract_id_from_iri(&metadata.iri));

        // Map ontology metadata
        schema.id = Some(metadata.iri.clone());
        schema.title = Some(metadata.title().to_string());
        schema.description = metadata.comment.clone();
        schema.version = metadata.version.clone();

        schema
            .annotations
            .insert(SOURCE_FORMAT_KEY.to_string(), OWL_SOURCE_FORMAT.to_string());

        // Map enums: each `owl:oneOf` member becomes a permissible value.
        // A value IRI the writer derives from the enum's own IRI reads back
        // as its key; a member outside that namespace is a `meaning:` IRI,
        // keyed by its label, with the IRI preserved as the value's meaning.
        for owl_enum in &metadata.enums {
            let mut enum_def = crate::linkml::EnumDefinition::new(&owl_enum.id);
            enum_def.description = owl_enum.comment.clone();
            enum_def.enum_uri = Some(owl_enum.iri.clone());
            for value in &owl_enum.values {
                let (key, meaning) = match permissible_value_key(&owl_enum.iri, &value.iri) {
                    Some(key) => (key, None),
                    None => (
                        value
                            .label
                            .clone()
                            .unwrap_or_else(|| extract_id_from_iri(&value.iri)),
                        Some(value.iri.clone()),
                    ),
                };
                enum_def.permissible_values.insert(
                    key.clone(),
                    crate::linkml::PermissibleValue {
                        text: value.label.clone().unwrap_or(key),
                        description: value.comment.clone(),
                        meaning,
                    },
                );
            }
            for text in &owl_enum.literals {
                enum_def
                    .permissible_values
                    .entry(text.clone())
                    .or_insert_with(|| crate::linkml::PermissibleValue {
                        text: text.clone(),
                        description: None,
                        meaning: None,
                    });
            }
            if enum_def.is_open() {
                warnings.push(format!(
                    "no member of the `owl:oneOf` of <{}> is read, so its enum lists no \
                     values and takes any string",
                    owl_enum.iri
                ));
            } else if owl_enum.unread > 0 {
                warnings.push(format!(
                    "{} of the `owl:oneOf` members of <{}> are not read as enum values: \
                     each is a blank node, not an IRI or a literal",
                    owl_enum.unread, owl_enum.iri
                ));
            }
            schema.enums.insert(owl_enum.id.clone(), enum_def);
        }

        // A definition's deprecation, SKOS mappings, aliases, and see-also
        // links, as the reader found them on the OWL entity.
        macro_rules! read_annotations_into {
            ($def:expr, $ann:expr) => {{
                let ann = &$ann;
                if ann.deprecated {
                    $def.deprecated = Some(String::new());
                }
                $def.aliases = ann.aliases.clone();
                $def.see_also = ann.see_also.clone();
                $def.exact_mappings = ann.exact_mappings.clone();
                $def.close_mappings = ann.close_mappings.clone();
                $def.related_mappings = ann.related_mappings.clone();
                $def.narrow_mappings = ann.narrow_mappings.clone();
                $def.broad_mappings = ann.broad_mappings.clone();
            }};
        }

        // Map datatypes, each a type of the primitive its XSD datatype has.
        // A name another datatype, class, or enum also takes would leave a
        // slot's range ambiguous.
        let mut names = std::collections::HashMap::<&str, usize>::new();
        for id in metadata
            .datatypes
            .iter()
            .map(|d| d.id.as_str())
            .chain(metadata.classes.iter().map(|c| c.id.as_str()))
            .chain(metadata.enums.iter().map(|e| e.id.as_str()))
        {
            *names.entry(id).or_default() += 1;
        }
        let read_type = |datatype: &crate::owl_model::OntologyDatatype| {
            if names[datatype.id.as_str()] > 1 {
                return Err(format!(
                    "another datatype, class, or enum is also named `{}`",
                    datatype.id
                ));
            }
            let definition = datatype.definition.as_ref().map_err(|r| r.to_string())?;
            let read = crate::primitives::type_of_datatype(&datatype.iri, &definition.on_datatype)
                .ok_or(UNREAD_DATATYPE)?;
            let mut type_def = crate::linkml::TypeDefinition::new(&datatype.id);
            type_def.typeof_ = Some(read.primitive.to_string());
            type_def.uri = Some(read.uri);
            type_def.definition_uri = read.definition_uri;
            type_def.description = datatype.comment.clone();
            read_annotations_into!(type_def, datatype.annotations);
            type_def.pattern = definition.pattern.clone();
            type_def.minimum_value = definition.minimum;
            type_def.maximum_value = definition.maximum;
            Ok(type_def)
        };
        let mut datatype_ids = std::collections::HashMap::new();
        for datatype in &metadata.datatypes {
            match read_type(datatype) {
                Ok(type_def) => {
                    datatype_ids.insert(datatype.iri.as_str(), datatype.id.clone());
                    schema.types.insert(datatype.id.clone(), type_def);
                }
                Err(reason) => warnings.push(format!(
                    "datatype <{}> is not read as a type: {reason}",
                    datatype.iri
                )),
            }
        }

        // Map classes
        for owl_class in &metadata.classes {
            let mut class_def = ClassDefinition::new(&owl_class.id);
            class_def.description = owl_class.comment.clone();
            class_def.class_uri = Some(owl_class.iri.clone());

            // Map superclass to is_a
            if let Some(ref superclass_iri) = owl_class.superclass_iri {
                let superclass_id = extract_id_from_iri(superclass_iri);
                class_def.is_a = Some(superclass_id);
            }

            read_annotations_into!(class_def, owl_class.annotations);

            // Store label in annotations if different from id
            if let Some(ref label) = owl_class.label
                && label != &owl_class.id
            {
                class_def
                    .annotations
                    .insert("panschema:label".to_string(), label.clone());
            }

            schema.classes.insert(owl_class.id.clone(), class_def);
        }

        // Map properties to slots
        let property_iris: std::collections::BTreeSet<&str> =
            metadata.properties.iter().map(|p| p.iri.as_str()).collect();
        for owl_prop in &metadata.properties {
            let mut slot_def = SlotDefinition::new(&owl_prop.id);
            slot_def.description = owl_prop.comment.clone();
            slot_def.slot_uri = Some(owl_prop.iri.clone());
            // A property in the ontology's own namespace is its own term,
            // whatever namespace a file importing it mints in; one
            // elsewhere (`dcterms:title`) stays borrowed.
            if crate::linkml_resolve::in_native_namespace(&schema, &owl_prop.iri) {
                slot_def.definition_uri = Some(owl_prop.iri.clone());
            }

            // Map domain
            if let Some(ref domain_iri) = owl_prop.domain_iri {
                let domain_id = extract_id_from_iri(domain_iri);
                slot_def.domain = Some(domain_id);
            }

            // A slot ranged on a datatype read as a type ranges on the type;
            // any other range, a class, an enum, or an XSD datatype, by the
            // name it reads as.
            if let Some(ref range_iri) = owl_prop.range_iri {
                slot_def.range = Some(
                    datatype_ids
                        .get(range_iri.as_str())
                        .cloned()
                        .unwrap_or_else(|| Self::map_xsd_to_linkml(range_iri)),
                );
            }

            // Map inverse relationship
            if let Some(ref inverse_iri) = owl_prop.inverse_of_iri {
                let inverse_id = extract_id_from_iri(inverse_iri);
                slot_def.inverse = Some(inverse_id);
            }

            // rdfs:subPropertyOf → slot-level is_a, only when the parent is
            // a property this ontology defines: an external parent (a
            // dcterms: term, an OWL builtin) names no slot here, and
            // localizing it would re-emit the relation against a freshly
            // minted local IRI. A reflexive axiom (`p subPropertyOf p`,
            // asserted by entailment-materialized ontologies) says nothing
            // and is skipped silently. Several axioms project onto LinkML's
            // single-valued `is_a` deterministically — the lexicographically
            // first qualifying parent wins, whatever the graph's order.
            // Every dropped axiom is warned: the projection is lossy and
            // the loss must be visible, not silent.
            let chosen = owl_prop
                .sub_property_of_iris
                .iter()
                .find(|iri| property_iris.contains(iri.as_str()) && **iri != owl_prop.iri);
            if let Some(parent_iri) = chosen {
                slot_def.is_a = Some(extract_id_from_iri(parent_iri));
            }
            for dropped in &owl_prop.sub_property_of_iris {
                if Some(dropped) == chosen || *dropped == owl_prop.iri {
                    continue;
                }
                warnings.push(match chosen {
                    Some(kept) if property_iris.contains(dropped.as_str()) => format!(
                        "property `{}` has several rdfs:subPropertyOf axioms; kept `{}`, \
                         dropped `{}` (LinkML slot `is_a` holds one parent)",
                        owl_prop.id,
                        extract_id_from_iri(kept),
                        extract_id_from_iri(dropped),
                    ),
                    _ => format!(
                        "property `{}` is rdfs:subPropertyOf <{dropped}>, which this ontology \
                         does not define — the axiom cannot be represented and was dropped",
                        owl_prop.id,
                    ),
                });
            }

            // OWL relationship characteristics.
            let chars = &owl_prop.characteristics;
            slot_def.symmetric = chars.symmetric;
            slot_def.asymmetric = chars.asymmetric;
            slot_def.reflexive = chars.reflexive;
            slot_def.irreflexive = chars.irreflexive;
            slot_def.transitive = chars.transitive;

            read_annotations_into!(slot_def, owl_prop.annotations);

            // Store property type in annotations
            let prop_type = match owl_prop.property_type {
                PropertyType::ObjectProperty => "ObjectProperty",
                PropertyType::DatatypeProperty => "DatatypeProperty",
            };
            slot_def.annotations.insert(
                "panschema:owl_property_type".to_string(),
                prop_type.to_string(),
            );

            // Store label in annotations if different from id
            if let Some(ref label) = owl_prop.label
                && label != &owl_prop.id
            {
                slot_def
                    .annotations
                    .insert("panschema:label".to_string(), label.clone());
            }

            // `rdfs:domain` states which class carries the property, so the
            // class must list it. Without this the slot exists only at
            // schema level and the shared resolver — which every writer
            // asks for a class's effective slots — reports the class as
            // having none, so an ontology that plainly declares fields
            // projects to empty structs, empty tables, and no shapes.
            //
            // A property with no domain belongs to no class in particular
            // and stays schema-level, exactly as before.
            if let Some(domain) = &slot_def.domain
                && let Some(class) = schema.classes.get_mut(domain)
                && !class.slots.contains(&owl_prop.id)
            {
                class.slots.push(owl_prop.id.clone());
            }

            schema.slots.insert(owl_prop.id.clone(), slot_def);
        }

        // Map individuals as annotations on the schema
        // (LinkML doesn't have a direct equivalent, so we store them as metadata)
        if !metadata.individuals.is_empty() {
            let individual_names: Vec<_> = metadata
                .individuals
                .iter()
                .map(|ind| ind.id.clone())
                .collect();
            schema.annotations.insert(
                "panschema:individuals".to_string(),
                individual_names.join(","),
            );

            // Store detailed individual data in annotations
            for individual in &metadata.individuals {
                let key = format!("panschema:individual:{}", individual.id);
                let types = individual.type_iris.join(",");
                schema.annotations.insert(key, types);

                // Store IRI
                let iri_key = format!("panschema:individual:{}:_iri", individual.id);
                schema.annotations.insert(iri_key, individual.iri.clone());

                // Store label if present
                if let Some(ref label) = individual.label {
                    let label_key = format!("panschema:individual:{}:_label", individual.id);
                    schema.annotations.insert(label_key, label.clone());
                }

                // Store comment if present
                if let Some(ref comment) = individual.comment {
                    let comment_key = format!("panschema:individual:{}:_comment", individual.id);
                    schema.annotations.insert(comment_key, comment.clone());
                }

                // Store property values
                for pv in &individual.property_values {
                    let pv_key =
                        format!("panschema:individual:{}:{}", individual.id, pv.property_id);
                    schema.annotations.insert(pv_key, pv.value.clone());

                    // Store property label if present
                    if let Some(ref prop_label) = pv.property_label {
                        let prop_label_key = format!(
                            "panschema:individual:{}:{}:_label",
                            individual.id, pv.property_id
                        );
                        schema
                            .annotations
                            .insert(prop_label_key, prop_label.clone());
                    }
                }
            }
        }

        schema
    }

    /// The LinkML type a datatype range IRI reads as: the primitive of an
    /// XSD datatype, else the IRI's local name.
    fn map_xsd_to_linkml(range_iri: &str) -> String {
        crate::primitives::primitive_of_xsd(range_iri)
            .map_or_else(|| extract_id_from_iri(range_iri), str::to_string)
    }
}

impl Default for OwlReader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader for OwlReader {
    fn read(&self, input: &Path) -> IoResult<SchemaDefinition> {
        self.read_with_warnings(input).map(|(schema, _)| schema)
    }

    fn read_with_warnings(&self, input: &Path) -> IoResult<(SchemaDefinition, Vec<String>)> {
        let metadata = Self::parse_ontology(input).map_err(|e| IoError::Parse(e.to_string()))?;
        let mut warnings = Vec::new();
        let schema = Self::map_to_linkml(&metadata, &mut warnings);
        Ok((schema, warnings))
    }

    fn supported_extensions(&self) -> &[&str] {
        &["ttl", "turtle"]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instances::InstanceSet;
    use crate::io::Reader;
    use std::path::PathBuf;

    fn reference_ontology_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("reference.ttl")
    }

    /// A malformed Turtle file the dependency parser panics on (a debug
    /// assertion in sophia_turtle 0.10, found by fuzzing) must come back
    /// as an error like any other malformed file — the reader's contract
    /// does not care whose code the panic is in.
    #[test]
    fn a_parser_panicking_input_returns_an_error_not_a_crash() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("turtle_parser_panic.ttl");
        let result = OwlReader::new().read(&fixture);
        assert!(
            result.is_err(),
            "a malformed file is a returned error, never a panic"
        );
    }

    /// Write a TTL string to a temp file and read it back through the
    /// full reader path.
    fn read_ttl(ttl: &str) -> SchemaDefinition {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("schema.ttl");
        std::fs::write(&path, ttl).expect("write ttl");
        OwlReader::new().read(&path).expect("read ttl")
    }

    /// A datatype panschema writes for a custom type reads back as a type
    /// of the primitive its XSD datatype has, with the facets it restricts
    /// that datatype by, at its own IRI; where the XSD datatype is narrower
    /// than the primitive's own, the type's `uri` names that datatype
    /// instead, and its IRI is kept as the type's `definition_uri`. A
    /// pattern reads in LinkML's searching form. A slot ranged on it keeps
    /// the type as its range. A datatype defined any other way, or sharing
    /// its name with another element, is not read, with a warning naming it
    /// and saying why, and a datatype RDF or XSD defines is theirs.
    #[test]
    fn a_datatype_reads_back_as_a_type_with_its_facets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("schema.ttl");
        std::fs::write(
            &path,
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix t: <https://example.org/t/> .
@prefix a: <https://example.org/a/> .
@prefix b: <https://example.org/b/> .
@prefix c: <https://example.org/c/> .
<https://example.org/t> a owl:Ontology .
t:Zip a rdfs:Datatype ; rdfs:comment "A postal code." ;
  owl:equivalentClass [ a rdfs:Datatype ; owl:onDatatype xsd:string ;
    owl:withRestrictions ( [ xsd:pattern "[0-9]{5}" ] ) ] .
t:Price a rdfs:Datatype ;
  owl:equivalentClass [ a rdfs:Datatype ; owl:onDatatype xsd:string ;
    owl:withRestrictions ( [ xsd:pattern "$[0-9]+|free" ] ) ] .
t:Small a rdfs:Datatype ;
  owl:equivalentClass [ a rdfs:Datatype ; owl:onDatatype xsd:integer ;
    owl:withRestrictions ( [ xsd:minInclusive 1 ] [ xsd:maxInclusive 10 ] ) ] .
t:Ratio a rdfs:Datatype ; owl:equivalentClass xsd:double .
t:Tally a rdfs:Datatype ; owl:equivalentClass xsd:nonNegativeInteger .
t:zip a owl:DatatypeProperty ; rdfs:range t:Zip .
t:tally a owl:DatatypeProperty ; rdfs:range t:Tally .
xsd:string a rdfs:Datatype .
t:Len a rdfs:Datatype ;
  owl:equivalentClass [ a rdfs:Datatype ; owl:onDatatype xsd:string ;
    owl:withRestrictions ( [ xsd:length 5 ] ) ] .
t:Both a rdfs:Datatype ;
  owl:equivalentClass [ a rdfs:Datatype ; owl:onDatatype xsd:integer ;
    owl:withRestrictions ( [ xsd:minInclusive 1 ; xsd:maxInclusive 2 ] ) ] .
t:Odd a rdfs:Datatype ;
  owl:equivalentClass [ a rdfs:Datatype ; owl:onDatatype t:Zip ;
    owl:withRestrictions ( [ xsd:pattern "^1" ] ) ] .
t:Two a rdfs:Datatype ; owl:equivalentClass xsd:string, xsd:integer .
rdf:PlainLiteral a rdfs:Datatype .
t:Twice a rdfs:Datatype ;
  owl:equivalentClass [ a rdfs:Datatype ; owl:onDatatype xsd:string ;
    owl:withRestrictions ( [ xsd:pattern "[0-9]{5}" ] [ xsd:pattern "9.*" ] ) ] .
t:Recent a rdfs:Datatype ;
  owl:equivalentClass [ a rdfs:Datatype ; owl:onDatatype xsd:date ;
    owl:withRestrictions ( [ xsd:minInclusive "2020-01-01"^^xsd:date ] ) ] .
t:Endless a rdfs:Datatype ;
  owl:equivalentClass [ a rdfs:Datatype ; owl:onDatatype xsd:double ;
    owl:withRestrictions ( [ xsd:minInclusive "NaN"^^xsd:double ] ) ] .
t:Digits a rdfs:Datatype ;
  owl:equivalentClass [ a rdfs:Datatype ; owl:onDatatype xsd:integer ;
    owl:withRestrictions ( [ xsd:pattern "[0-9]{3}" ] ) ] .
t:Name a rdfs:Datatype ;
  owl:equivalentClass [ a rdfs:Datatype ; owl:onDatatype xsd:string ;
    owl:withRestrictions ( [ xsd:pattern "\\i\\c*" ] ) ] .
a:Code a rdfs:Datatype ; owl:equivalentClass xsd:string .
b:Code a rdfs:Datatype ; owl:equivalentClass xsd:integer .
t:Widget a rdfs:Datatype ; owl:equivalentClass xsd:string .
c:Widget a owl:Class .
"#,
        )
        .expect("write ttl");
        let (schema, warnings) = OwlReader::new()
            .read_with_warnings(&path)
            .expect("read ttl");
        let mut declined: Vec<(&str, &str)> = warnings
            .iter()
            .filter_map(|warning| {
                let (iri, reason) = warning.strip_prefix("datatype <")?.split_once('>')?;
                Some((
                    iri.strip_prefix("https://example.org/")?,
                    reason.strip_prefix(" is not read as a type: ")?,
                ))
            })
            .collect();
        declined.sort_unstable();
        let unread = "it is not one XSD datatype, alone or restricted by facets";
        assert_eq!(
            declined,
            [
                (
                    "a/Code",
                    "another datatype, class, or enum is also named `Code`"
                ),
                (
                    "b/Code",
                    "another datatype, class, or enum is also named `Code`"
                ),
                ("t/Both", unread),
                (
                    "t/Digits",
                    "it restricts a datatype that is not text by a pattern"
                ),
                ("t/Endless", "a bound is not a finite number"),
                (
                    "t/Len",
                    "it restricts a facet other than a pattern and inclusive bounds"
                ),
                (
                    "t/Name",
                    "its pattern uses XSD syntax LinkML's patterns have no form for"
                ),
                ("t/Odd", unread),
                ("t/Recent", "it bounds a datatype that is not a number"),
                ("t/Twice", "it restricts one facet twice"),
                ("t/Two", unread),
                (
                    "t/Widget",
                    "another datatype, class, or enum is also named `Widget`"
                ),
            ],
            "each datatype the reader cannot read is named once, with the reason: \
             {warnings:?}"
        );
        let read: Vec<_> = schema
            .types
            .iter()
            .map(|(name, t)| {
                (
                    name.as_str(),
                    t.typeof_.as_deref(),
                    t.uri.as_deref(),
                    t.pattern.as_deref(),
                    t.minimum_value,
                    t.maximum_value,
                )
            })
            .collect();
        assert_eq!(
            read,
            [
                (
                    "Price",
                    Some("string"),
                    Some("https://example.org/t/Price"),
                    Some("^\\$[0-9]+$|^free$"),
                    None,
                    None
                ),
                (
                    "Ratio",
                    Some("double"),
                    Some("https://example.org/t/Ratio"),
                    None,
                    None,
                    None
                ),
                (
                    "Small",
                    Some("integer"),
                    Some("https://example.org/t/Small"),
                    None,
                    Some(1.0),
                    Some(10.0)
                ),
                (
                    "Tally",
                    Some("integer"),
                    Some("http://www.w3.org/2001/XMLSchema#nonNegativeInteger"),
                    None,
                    None,
                    None
                ),
                (
                    "Zip",
                    Some("string"),
                    Some("https://example.org/t/Zip"),
                    Some("^[0-9]{5}$"),
                    None,
                    None
                ),
            ]
        );
        assert_eq!(
            schema.types["Zip"].description.as_deref(),
            Some("A postal code.")
        );
        assert_eq!(
            (
                schema.slots["zip"].range.as_deref(),
                schema.slots["tally"].range.as_deref()
            ),
            (Some("Zip"), Some("Tally")),
            "a slot ranged on a datatype keeps the type as its range"
        );
        assert_eq!(
            crate::linkml_resolve::type_iri_string("Tally", &schema.types["Tally"], &schema),
            "https://example.org/t/Tally",
            "a type read at a narrower XSD datatype keeps its datatype's IRI"
        );
    }

    // Turtle resolves a relative IRI against the document's own location when
    // the file declares no `@base`; published ontologies do write them (the
    // LinkML metamodel's OWL export has `bibo:status <testing>`).
    #[test]
    fn a_relative_iri_without_a_base_resolves_against_the_file() {
        let schema = read_ttl(
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix bibo: <http://purl.org/ontology/bibo/> .
<http://example.org/onto/> a owl:Ontology ; bibo:status <testing> .
<Person> a owl:Class .
"#,
        );
        // Resolved against the ontology IRI, not the file's path on disk, so
        // the output is the same on every machine and leaks no directory.
        assert_eq!(
            schema.classes["Person"].class_uri.as_deref(),
            Some("http://example.org/onto/Person"),
            "classes read: {:?}",
            schema.classes.keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_relative_ontology_iri_without_a_base_is_an_error_that_says_so() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("schema.ttl");
        std::fs::write(
            &path,
            "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n<> a owl:Ontology .\n",
        )
        .expect("write ttl");
        let err = OwlReader::new()
            .read(&path)
            .expect_err("no base to resolve <> against");
        assert!(err.to_string().contains("@base"), "{err}");
    }

    /// An `rdfs:subPropertyOf` between two named properties reads back as
    /// slot-level `is_a`, so the subset relation survives an OWL round-trip
    /// the same way `owl:inverseOf` does.
    #[test]
    fn a_sub_property_axiom_reads_back_as_slot_is_a() {
        let schema = read_ttl(
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix : <https://example.org/s#> .
<https://example.org/s> a owl:Ontology .
:hasName a owl:DatatypeProperty ; rdfs:range xsd:string .
:hasNickname a owl:DatatypeProperty ; rdfs:subPropertyOf :hasName ; rdfs:range xsd:string .
"#,
        );
        assert_eq!(
            schema.slots["hasNickname"].is_a.as_deref(),
            Some("hasName"),
            "the sub-property axiom must land on the specializing slot"
        );
        assert_eq!(schema.slots["hasName"].is_a, None);
    }

    /// A projection the IR cannot hold is warned, not silent: surplus
    /// `rdfs:subPropertyOf` axioms (LinkML `is_a` is single-valued) name
    /// what was kept and what was dropped, and an external parent names
    /// the IRI that could not be represented.
    #[test]
    fn dropped_sub_property_axioms_are_warned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("schema.ttl");
        std::fs::write(
            &path,
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix : <https://example.org/s#> .
<https://example.org/s> a owl:Ontology .
:aParent a owl:ObjectProperty .
:bParent a owl:ObjectProperty .
:child a owl:ObjectProperty ; rdfs:subPropertyOf :child , :aParent , :bParent .
:hasAuthor a owl:ObjectProperty ; rdfs:subPropertyOf <http://purl.org/dc/terms/creator> .
:mixed a owl:ObjectProperty ; rdfs:subPropertyOf :aParent , <http://purl.org/dc/terms/relation> .
"#,
        )
        .expect("write ttl");
        let (schema, warnings) =
            crate::io::Reader::read_with_warnings(&OwlReader::new(), &path).expect("read ttl");

        assert_eq!(schema.slots["child"].is_a.as_deref(), Some("aParent"));
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("child") && w.contains("aParent") && w.contains("bParent")),
            "the surplus axiom must be warned, naming kept and dropped; got: {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("hasAuthor") && w.contains("http://purl.org/dc/terms/creator")),
            "the unrepresentable external parent must be warned; got: {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("mixed")
                && w.contains("http://purl.org/dc/terms/relation")
                && w.contains("does not define")),
            "an external parent beside a kept one still gets the external message; got: {warnings:?}"
        );
        assert_eq!(
            warnings.len(),
            3,
            "kept parents and reflexive axioms produce no warning; got: {warnings:?}"
        );
    }

    /// An external super-property — a dcterms: term, an OWL builtin —
    /// names no slot in this schema, so it does not localize into `is_a`:
    /// the axiom is a reference into a vocabulary the IR cannot express,
    /// and localizing it would re-emit the relation against a freshly
    /// minted local IRI.
    #[test]
    fn an_external_super_property_does_not_localize() {
        let schema = read_ttl(
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix : <https://example.org/s#> .
<https://example.org/s> a owl:Ontology .
:hasAuthor a owl:ObjectProperty ; rdfs:subPropertyOf <http://purl.org/dc/terms/creator> .
"#,
        );
        assert_eq!(
            schema.slots["hasAuthor"].is_a, None,
            "an external parent must not become a local slot reference"
        );
    }

    /// A reflexive axiom (`p subPropertyOf p`, asserted by every
    /// entailment-materialized ontology) says nothing — the real parent
    /// wins even when the self-reference sorts first.
    #[test]
    fn a_reflexive_sub_property_axiom_is_ignored() {
        let schema = read_ttl(
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix : <https://example.org/s#> .
<https://example.org/s> a owl:Ontology .
:aChild a owl:ObjectProperty ; rdfs:subPropertyOf :aChild , :bParent .
:bParent a owl:ObjectProperty .
"#,
        );
        assert_eq!(
            schema.slots["aChild"].is_a.as_deref(),
            Some("bParent"),
            "the self-axiom must not shadow the genuine parent"
        );
    }

    /// Several super-property axioms project onto LinkML's single-valued
    /// `is_a` deterministically — the lexicographically first parent this
    /// ontology defines — whatever order the graph yields them in.
    #[test]
    fn several_super_properties_project_deterministically() {
        let schema = read_ttl(
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix : <https://example.org/s#> .
<https://example.org/s> a owl:Ontology .
:aParent a owl:ObjectProperty .
:bParent a owl:ObjectProperty .
:child a owl:ObjectProperty ; rdfs:subPropertyOf :bParent , :aParent .
"#,
        );
        assert_eq!(
            schema.slots["child"].is_a.as_deref(),
            Some("aParent"),
            "the projection must not depend on graph iteration order"
        );
    }

    /// An `owl:Class` closed by `owl:oneOf` over named individuals is
    /// LinkML's enum, and reads back as one: an `EnumDefinition` carrying
    /// each value's key, label, and description — not a class. This is the
    /// shape panschema's own Turtle writer emits, so it is also what makes
    /// the enum half of a round-trip hold.
    #[test]
    fn a_one_of_closed_class_reads_back_as_an_enum() {
        let schema = read_ttl(
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix ex: <https://example.org/s#> .

<https://example.org/s> a owl:Ontology .

ex:Status a owl:Class ;
  rdfs:label "Status" ;
  rdfs:comment "The lifecycle status." ;
  owl:oneOf ( <https://example.org/s#Status/open> <https://example.org/s#Status/closed> ) .

<https://example.org/s#Status/open> a owl:NamedIndividual, ex:Status ;
  rdfs:label "open" ;
  rdfs:comment "Still going." .

<https://example.org/s#Status/closed> a owl:NamedIndividual, ex:Status ;
  rdfs:label "closed" .

ex:Ticket a owl:Class ;
  rdfs:label "Ticket" .

ex:status a owl:ObjectProperty ;
  rdfs:domain ex:Ticket ;
  rdfs:range ex:Status .
"#,
        );

        let status = schema
            .enums
            .get("Status")
            .expect("Status should read back as an enum");
        assert_eq!(status.description.as_deref(), Some("The lifecycle status."));
        let open = status
            .permissible_values
            .get("open")
            .expect("value `open` present");
        assert_eq!(open.text, "open");
        assert_eq!(open.description.as_deref(), Some("Still going."));
        assert!(status.permissible_values.contains_key("closed"));

        assert!(
            !schema.classes.contains_key("Status"),
            "a oneOf-closed class is an enum, not a class; classes: {:?}",
            schema.classes.keys().collect::<Vec<_>>()
        );
        let ticket = schema.classes.get("Ticket").expect("Ticket stays a class");
        let effective = crate::linkml_resolve::resolve_effective_slots(ticket, &schema);
        assert_eq!(
            effective.get("status").and_then(|s| s.range.clone()),
            Some("Status".to_string()),
            "the enum-ranged slot's range should resolve to the enum by name"
        );
    }

    /// The `owl:oneOf` walk stops at `rdf:nil` because nil *is* the list
    /// terminator — not merely because nil happens to carry no
    /// `rdf:first`. A malformed graph that asserts triples about `rdf:nil`
    /// must not smuggle an extra value into every enum in the file.
    #[test]
    fn a_graph_asserting_triples_about_nil_cannot_extend_an_enum() {
        let schema = read_ttl(
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix ex: <https://example.org/s#> .

<https://example.org/s> a owl:Ontology .

ex:Color a owl:Class ;
  rdfs:label "Color" ;
  owl:oneOf ( <https://example.org/s#Color/red> ) .

<https://example.org/s#Color/red> a owl:NamedIndividual, ex:Color ;
  rdfs:label "red" .

# Hostile / malformed: rdf:nil is not a list cell, whatever this claims.
rdf:nil rdf:first <https://example.org/s#Color/smuggled> ;
  rdf:rest rdf:nil .
"#,
        );
        let color = schema.enums.get("Color").expect("Color enum");
        assert_eq!(
            color.permissible_values.keys().collect::<Vec<_>>(),
            vec!["red"],
            "the walk must stop at rdf:nil, not read values off it"
        );
    }

    /// An enum whose local name collides with an XSD alias is still an
    /// enum reference, not a datatype. `int` maps to `integer` under the
    /// XSD fallback, so if the known-enum check is skipped the range
    /// dangles.
    #[test]
    fn an_enum_named_like_an_xsd_alias_still_resolves_as_the_enum() {
        let schema = read_ttl(
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix ex: <https://example.org/s#> .

<https://example.org/s> a owl:Ontology .

ex:int a owl:Class ;
  rdfs:label "int" ;
  owl:oneOf ( <https://example.org/s#int/one> ) .

<https://example.org/s#int/one> a owl:NamedIndividual, ex:int ;
  rdfs:label "one" .

ex:Ticket a owl:Class ; rdfs:label "Ticket" .

ex:kind a owl:ObjectProperty ;
  rdfs:domain ex:Ticket ;
  rdfs:range ex:int .
"#,
        );
        assert!(schema.enums.contains_key("int"), "the enum reads back");
        let ticket = schema.classes.get("Ticket").expect("Ticket class");
        let effective = crate::linkml_resolve::resolve_effective_slots(ticket, &schema);
        assert_eq!(
            effective.get("kind").and_then(|s| s.range.clone()),
            Some("int".to_string()),
            "the range must name the enum, not be rewritten to `integer` by \
             the XSD fallback"
        );
    }

    /// The IR has no other record of an OWL enum's IRI, and LinkML's
    /// default for a lowercase name (`ex:status` -> `ex:Status`) is a
    /// different IRI, so writing the enum back would move it.
    #[test]
    fn an_enum_read_from_owl_keeps_its_iri() {
        let schema = read_ttl(
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix ex: <https://example.org/s#> .

<https://example.org/s> a owl:Ontology .

ex:status a owl:Class ;
  rdfs:label "status" ;
  owl:oneOf ( <https://example.org/s#status/open> ) .

<https://example.org/s#status/open> a owl:NamedIndividual, ex:status ;
  rdfs:label "open" .
"#,
        );
        assert_eq!(
            crate::linkml_resolve::enum_iri_string("status", &schema),
            "https://example.org/s#status"
        );
        let open = &schema.enums["status"].permissible_values["open"];
        assert_eq!(
            crate::linkml_resolve::permissible_value_iri("status", "open", open, &schema),
            "https://example.org/s#status/open",
            "and so do its values"
        );
    }

    /// A malformed graph can close an `rdf:rest` cycle that never reaches
    /// nil. The walk must terminate anyway — a hostile input gets to be
    /// wrong, not to hang the reader.
    #[test]
    fn a_cyclic_one_of_list_terminates_instead_of_hanging() {
        let schema = read_ttl(
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix ex: <https://example.org/s#> .

<https://example.org/s> a owl:Ontology .

ex:Color a owl:Class ;
  rdfs:label "Color" ;
  owl:oneOf ex:cell1 .

ex:cell1 rdf:first <https://example.org/s#Color/red> ; rdf:rest ex:cell2 .
ex:cell2 rdf:first <https://example.org/s#Color/blue> ; rdf:rest ex:cell1 .

<https://example.org/s#Color/red> a owl:NamedIndividual, ex:Color ;
  rdfs:label "red" .
<https://example.org/s#Color/blue> a owl:NamedIndividual, ex:Color ;
  rdfs:label "blue" .
"#,
        );
        let color = schema.enums.get("Color").expect("Color enum");
        assert_eq!(
            color.permissible_values.keys().collect::<Vec<_>>(),
            vec!["blue", "red"],
            "each member is read once and the cycle ends the walk"
        );
    }

    /// An enum that lists no values takes any string in LinkML, which an
    /// `owl:oneOf` never means, so a member that is not read is reported.
    #[test]
    fn a_one_of_member_is_a_value_when_it_is_a_literal_and_reported_when_it_is_unread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("schema.ttl");
        std::fs::write(
            &path,
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix ex: <https://example.org/s#> .

<https://example.org/s> a owl:Ontology .

ex:Text a owl:Class ; owl:oneOf ( "open" "sealed" ) .
ex:Mixed a owl:Class ; owl:oneOf ( [] <https://example.org/s#Mixed/kept> "last" ) .
ex:Nothing a owl:Class ; owl:oneOf () .
ex:Unnamed a owl:Class ; owl:oneOf ( [] ) .
"#,
        )
        .expect("write ttl");

        let (schema, warnings) = OwlReader::new().read_with_warnings(&path).expect("read");

        let values = |name: &str| -> Vec<&str> {
            let values = &schema.enums[name].permissible_values;
            values.keys().map(String::as_str).collect()
        };
        assert_eq!(values("Text"), ["open", "sealed"]);
        assert_eq!(values("Mixed"), ["kept", "last"]);
        let about = |name: &str| -> Vec<&String> {
            warnings
                .iter()
                .filter(|w| w.contains(&format!("#{name}>")))
                .collect()
        };
        assert!(about("Text").is_empty(), "{warnings:?}");
        for name in ["Mixed", "Nothing", "Unnamed"] {
            assert_eq!(about(name).len(), 1, "`{name}`: {warnings:?}");
        }
        for name in ["Nothing", "Unnamed"] {
            assert!(about(name)[0].contains("any string"), "{warnings:?}");
        }
    }

    /// The enum's value individuals belong to the enum; they must not also
    /// surface as instance individuals, or every enum ships ghost records.
    #[test]
    fn enum_value_individuals_are_not_instance_individuals() {
        let schema = read_ttl(
            r#"@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix ex: <https://example.org/s#> .

<https://example.org/s> a owl:Ontology .

ex:Color a owl:Class ;
  rdfs:label "Color" ;
  owl:oneOf ( <https://example.org/s#Color/red> ) .

<https://example.org/s#Color/red> a owl:NamedIndividual, ex:Color ;
  rdfs:label "red" .

ex:Wine a owl:Class ; rdfs:label "Wine" .
ex:morgon a owl:NamedIndividual, ex:Wine ; rdfs:label "Morgon" .
"#,
        );

        assert!(schema.enums.contains_key("Color"));
        let individuals = schema
            .annotations
            .get_str("panschema:individuals")
            .map(String::from)
            .unwrap_or_default();
        assert!(
            individuals.contains("morgon"),
            "a real instance individual survives; got: {individuals}"
        );
        assert!(
            !individuals.contains("red"),
            "an enum value must not double as an instance individual; got: {individuals}"
        );
    }

    /// A property's `rdfs:domain` states which class carries it, so the
    /// class must come back owning that slot. Every writer that asks the
    /// shared resolver "what slots does this class have?" — Rust, Postgres,
    /// SHACL, JSON Schema — sees nothing otherwise, and emits a class with
    /// no fields from an ontology that plainly declares them.
    #[test]
    fn a_property_domain_makes_the_class_own_the_slot() {
        let schema = OwlReader::new()
            .read(&reference_ontology_path())
            .expect("read reference ontology");

        // `Animal` is the declared domain of hasOwner, hasAge, and relatedTo.
        let animal = schema.classes.get("Animal").expect("Animal class");
        let effective = crate::linkml_resolve::resolve_effective_slots(animal, &schema);
        for slot in ["hasOwner", "hasAge", "relatedTo"] {
            assert!(
                effective.contains_key(slot),
                "`{slot}` names Animal as its rdfs:domain, so the resolver must \
                 see it on Animal; got: {:?}",
                effective.keys().collect::<Vec<_>>()
            );
        }

        // Subclasses inherit it through `is_a`, so the whole hierarchy gains
        // the slots rather than only the declared domain.
        let dog = schema.classes.get("Dog").expect("Dog class");
        let inherited = crate::linkml_resolve::resolve_effective_slots(dog, &schema);
        assert!(
            inherited.contains_key("hasAge"),
            "Dog is a subclass of Animal, so it inherits Animal's slots; got: {:?}",
            inherited.keys().collect::<Vec<_>>()
        );
    }

    /// A property with no `rdfs:domain` belongs to no class in particular.
    /// It stays a schema-level slot rather than being attached to an
    /// arbitrary one — the fix for the domain case must not over-reach.
    #[test]
    fn a_property_without_a_domain_is_attached_to_no_class() {
        let schema = OwlReader::new()
            .read(&reference_ontology_path())
            .expect("read reference ontology");

        let undomained: Vec<&String> = schema
            .slots
            .iter()
            .filter(|(_, s)| s.domain.is_none())
            .map(|(name, _)| name)
            .collect();
        assert!(
            !undomained.is_empty(),
            "the fixture should carry at least one domain-less property"
        );
        for (class_name, class) in &schema.classes {
            for slot in &undomained {
                assert!(
                    !class.slots.contains(slot),
                    "`{slot}` has no rdfs:domain, so class `{class_name}` must \
                     not claim it"
                );
            }
        }
    }

    // Parser tests (moved from parser.rs)
    #[test]
    fn parses_reference_ontology() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        assert_eq!(meta.iri, "http://example.org/panschema/reference");
        assert_eq!(meta.label, Some("panschema Reference Ontology".to_string()));
        assert!(meta.comment.is_some());
        assert_eq!(meta.version, Some("0.2.0".to_string()));
    }

    #[test]
    fn extracts_classes_from_reference_ontology() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        // Reference ontology has 6 classes: Animal, Cat, Dog, Mammal, Person, Pet
        assert_eq!(meta.classes.len(), 6);

        // Classes should be sorted alphabetically by display label
        let class_labels: Vec<&str> = meta.classes.iter().map(|c| c.display_label()).collect();
        assert_eq!(
            class_labels,
            vec!["Animal", "Cat", "Dog", "Mammal", "Person", "Pet"]
        );

        // Check a specific class with subclass relationship
        let dog = meta.classes.iter().find(|c| c.id == "Dog").unwrap();
        assert_eq!(dog.label, Some("Dog".to_string()));
        assert_eq!(
            dog.comment,
            Some("A domesticated carnivorous mammal.".to_string())
        );
        assert_eq!(
            dog.superclass_iri,
            Some("http://example.org/panschema/reference#Mammal".to_string())
        );

        // Check a root class (no superclass)
        let animal = meta.classes.iter().find(|c| c.id == "Animal").unwrap();
        assert_eq!(animal.superclass_iri, None);
    }

    #[test]
    fn extracts_properties_from_reference_ontology() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        // Reference ontology has 5 properties: hasAge, hasName, hasOwner, owns, relatedTo
        assert_eq!(meta.properties.len(), 5);

        // Properties should be sorted alphabetically by display label
        let prop_labels: Vec<&str> = meta.properties.iter().map(|p| p.display_label()).collect();
        assert_eq!(
            prop_labels,
            vec!["has age", "has name", "has owner", "owns", "related to"]
        );
    }

    #[test]
    fn extracts_object_properties_with_domain_range() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        let has_owner = meta.properties.iter().find(|p| p.id == "hasOwner").unwrap();
        assert_eq!(has_owner.label, Some("has owner".to_string()));
        assert_eq!(
            has_owner.comment,
            Some("Relates an animal to its owner.".to_string())
        );
        assert_eq!(has_owner.property_type, PropertyType::ObjectProperty);
        assert_eq!(
            has_owner.domain_iri,
            Some("http://example.org/panschema/reference#Animal".to_string())
        );
        assert_eq!(
            has_owner.range_iri,
            Some("http://example.org/panschema/reference#Person".to_string())
        );
    }

    #[test]
    fn extracts_inverse_of_relationship() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        let owns = meta.properties.iter().find(|p| p.id == "owns").unwrap();
        assert_eq!(
            owns.inverse_of_iri,
            Some("http://example.org/panschema/reference#hasOwner".to_string())
        );
    }

    #[test]
    fn extracts_owl_deprecated_on_class() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        // `:Pet owl:deprecated true` is read into the class annotations.
        let pet = meta.classes.iter().find(|c| c.id == "Pet").unwrap();
        assert!(pet.annotations.deprecated);

        // An undeprecated class carries no deprecated flag.
        let dog = meta.classes.iter().find(|c| c.id == "Dog").unwrap();
        assert!(!dog.annotations.deprecated);
    }

    #[test]
    fn reads_deprecated_from_xsd_boolean_one_lexical() {
        // `owl:deprecated` accepts `"1"^^xsd:boolean` as a valid lexical
        // for `true`, not just the canonical `true`. The reader treats
        // both as deprecated; a `"0"` value is not deprecated.
        let ttl = concat!(
            "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n",
            "@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
            "@prefix ex: <http://example.org/> .\n",
            "ex:Ont a owl:Ontology .\n",
            "ex:Legacy a owl:Class ; owl:deprecated \"1\"^^xsd:boolean .\n",
            "ex:Live a owl:Class ; owl:deprecated \"0\"^^xsd:boolean .\n",
        );
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("deprecated.ttl");
        std::fs::write(&path, ttl).unwrap();
        let meta = OwlReader::parse_ontology(&path).expect("parse inline ontology");

        let legacy = meta.classes.iter().find(|c| c.id == "Legacy").unwrap();
        assert!(
            legacy.annotations.deprecated,
            "`\"1\"^^xsd:boolean` must read as deprecated"
        );
        let live = meta.classes.iter().find(|c| c.id == "Live").unwrap();
        assert!(
            !live.annotations.deprecated,
            "`\"0\"^^xsd:boolean` must not read as deprecated"
        );
    }

    #[test]
    fn extracts_alt_label_and_see_also_on_class() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        let person = meta.classes.iter().find(|c| c.id == "Person").unwrap();

        // skos:altLabel literals become aliases (order-independent).
        let mut aliases = person.annotations.aliases.clone();
        aliases.sort();
        assert_eq!(aliases, vec!["Human", "Individual"]);

        // rdfs:seeAlso IRIs become see_also references.
        assert_eq!(
            person.annotations.see_also,
            vec!["http://xmlns.com/foaf/0.1/Person"]
        );
    }

    #[test]
    fn extracts_skos_mappings_on_class() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        let person = meta.classes.iter().find(|c| c.id == "Person").unwrap();
        assert_eq!(
            person.annotations.exact_mappings,
            vec!["http://schema.org/Person"]
        );

        let cat = meta.classes.iter().find(|c| c.id == "Cat").unwrap();
        assert_eq!(
            cat.annotations.close_mappings,
            vec!["http://dbpedia.org/resource/Cat"]
        );
    }

    #[test]
    fn extracts_skos_mappings_on_property() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        let owns = meta.properties.iter().find(|p| p.id == "owns").unwrap();
        assert_eq!(
            owns.annotations.exact_mappings,
            vec!["http://purl.org/dc/terms/relation"]
        );
    }

    #[test]
    fn extracts_owl_characteristics_on_property() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        // `:relatedTo` is declared owl:SymmetricProperty and
        // owl:TransitiveProperty; the other characteristics stay unset.
        let related = meta
            .properties
            .iter()
            .find(|p| p.id == "relatedTo")
            .unwrap();
        assert!(related.characteristics.symmetric);
        assert!(related.characteristics.transitive);
        assert!(!related.characteristics.asymmetric);
        assert!(!related.characteristics.reflexive);
        assert!(!related.characteristics.irreflexive);

        // A plain object property carries no characteristics.
        let has_owner = meta.properties.iter().find(|p| p.id == "hasOwner").unwrap();
        assert!(!has_owner.characteristics.symmetric);
        assert!(!has_owner.characteristics.transitive);
    }

    #[test]
    fn extracts_datatype_properties() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        let has_age = meta.properties.iter().find(|p| p.id == "hasAge").unwrap();
        assert_eq!(has_age.property_type, PropertyType::DatatypeProperty);
        assert_eq!(
            has_age.domain_iri,
            Some("http://example.org/panschema/reference#Animal".to_string())
        );
        assert_eq!(
            has_age.range_iri,
            Some("http://www.w3.org/2001/XMLSchema#integer".to_string())
        );
        assert_eq!(has_age.inverse_of_iri, None);

        let has_name = meta.properties.iter().find(|p| p.id == "hasName").unwrap();
        assert_eq!(has_name.property_type, PropertyType::DatatypeProperty);
        assert_eq!(has_name.domain_iri, None); // hasName has no domain
        assert_eq!(
            has_name.range_iri,
            Some("http://www.w3.org/2001/XMLSchema#string".to_string())
        );
    }

    #[test]
    fn extracts_individuals_from_reference_ontology() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        // Reference ontology has 1 individual: fido
        assert_eq!(meta.individuals.len(), 1);

        let fido = &meta.individuals[0];
        assert_eq!(fido.id, "fido");
        assert_eq!(fido.label, Some("Fido".to_string()));
        assert_eq!(fido.iri, "http://example.org/panschema/reference#fido");
    }

    #[test]
    fn extracts_individual_types() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        let fido = &meta.individuals[0];
        // fido is a Dog (owl:NamedIndividual should be filtered out)
        assert_eq!(fido.type_iris.len(), 1);
        assert_eq!(
            fido.type_iris[0],
            "http://example.org/panschema/reference#Dog"
        );
    }

    #[test]
    fn extracts_individual_property_values() {
        let path = reference_ontology_path();
        let meta = OwlReader::parse_ontology(&path).expect("Failed to parse reference ontology");

        let fido = &meta.individuals[0];
        // fido has hasAge=5 and hasName="Fido"
        assert_eq!(fido.property_values.len(), 2);

        let has_age = fido
            .property_values
            .iter()
            .find(|pv| pv.property_id == "hasAge")
            .unwrap();
        assert_eq!(has_age.value, "5");
        assert_eq!(has_age.property_label, Some("has age".to_string()));

        let has_name = fido
            .property_values
            .iter()
            .find(|pv| pv.property_id == "hasName")
            .unwrap();
        assert_eq!(has_name.value, "Fido");
        assert_eq!(has_name.property_label, Some("has name".to_string()));
    }

    // Reader tests
    #[test]
    fn owl_reader_supports_ttl_extension() {
        let reader = OwlReader::new();
        assert!(reader.supports_extension("ttl"));
        assert!(reader.supports_extension("TTL"));
        assert!(reader.supports_extension("turtle"));
        assert!(!reader.supports_extension("yaml"));
    }

    #[test]
    fn owl_reader_parses_reference_ontology() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        assert_eq!(schema.name, "reference");
        assert!(schema.id.is_some());
    }

    #[test]
    fn owl_reader_maps_ontology_metadata() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        assert_eq!(
            schema.title,
            Some("panschema Reference Ontology".to_string())
        );
        assert!(schema.description.is_some());
        assert_eq!(schema.version, Some("0.2.0".to_string()));
    }

    #[test]
    fn owl_reader_preserves_source_format_annotation() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        assert_eq!(
            schema.annotations.get_str("panschema:source_format"),
            Some("owl")
        );
    }

    #[test]
    fn owl_reader_maps_classes() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        // Reference ontology has: Animal, Mammal, Dog, Cat, Person
        assert!(schema.classes.contains_key("Animal"));
        assert!(schema.classes.contains_key("Dog"));
        assert!(schema.classes.contains_key("Person"));

        // Check class hierarchy
        let dog = schema.classes.get("Dog").unwrap();
        assert_eq!(dog.is_a, Some("Mammal".to_string()));

        let mammal = schema.classes.get("Mammal").unwrap();
        assert_eq!(mammal.is_a, Some("Animal".to_string()));
    }

    #[test]
    fn owl_reader_maps_class_metadata() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        let animal = schema.classes.get("Animal").unwrap();
        assert!(animal.class_uri.is_some());
        assert!(animal.description.is_some());
    }

    #[test]
    fn owl_reader_maps_properties_to_slots() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        // Reference ontology has: hasOwner, owns, hasName, hasAge
        assert!(schema.slots.contains_key("hasOwner"));
        assert!(schema.slots.contains_key("owns"));
        assert!(schema.slots.contains_key("hasName"));
        assert!(schema.slots.contains_key("hasAge"));
    }

    #[test]
    fn owl_reader_maps_object_property_with_domain_range() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        let has_owner = schema.slots.get("hasOwner").unwrap();
        assert!(has_owner.domain.is_some());
        assert!(has_owner.range.is_some());
        assert_eq!(
            has_owner.annotations.get_str("panschema:owl_property_type"),
            Some("ObjectProperty")
        );
    }

    #[test]
    fn owl_reader_maps_datatype_property() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        let has_age = schema.slots.get("hasAge").unwrap();
        assert_eq!(has_age.range, Some("integer".to_string()));
        assert_eq!(
            has_age.annotations.get_str("panschema:owl_property_type"),
            Some("DatatypeProperty")
        );
    }

    #[test]
    fn owl_reader_maps_inverse_relationship() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        let owns = schema.slots.get("owns").unwrap();
        assert_eq!(owns.inverse, Some("hasOwner".to_string()));
    }

    #[test]
    fn owl_reader_maps_deprecated_to_ir() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        // `owl:deprecated true` on a class sets the IR `deprecated` flag.
        // RDF carries only the boolean, so the note text is empty but
        // present (Some, not None).
        let pet = schema.classes.get("Pet").unwrap();
        assert!(pet.deprecated.is_some());

        let dog = schema.classes.get("Dog").unwrap();
        assert!(dog.deprecated.is_none());
    }

    #[test]
    fn owl_reader_maps_aliases_and_see_also_to_ir() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        let person = schema.classes.get("Person").unwrap();
        let mut aliases = person.aliases.clone();
        aliases.sort();
        assert_eq!(aliases, vec!["Human", "Individual"]);
        assert_eq!(person.see_also, vec!["http://xmlns.com/foaf/0.1/Person"]);
    }

    #[test]
    fn owl_reader_maps_mappings_to_ir() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        let person = schema.classes.get("Person").unwrap();
        assert_eq!(person.exact_mappings, vec!["http://schema.org/Person"]);

        let owns = schema.slots.get("owns").unwrap();
        assert_eq!(
            owns.exact_mappings,
            vec!["http://purl.org/dc/terms/relation"]
        );
    }

    #[test]
    fn owl_reader_maps_characteristics_to_ir() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        let related = schema.slots.get("relatedTo").unwrap();
        assert!(related.symmetric);
        assert!(related.transitive);
        assert!(!related.reflexive);

        let owns = schema.slots.get("owns").unwrap();
        assert!(!owns.symmetric);
        assert!(!owns.transitive);
    }

    #[test]
    fn owl_reader_stores_individuals_in_annotations() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        // Reference ontology has: fido
        let individuals = schema.annotations.get_str("panschema:individuals");
        assert!(individuals.is_some());
        assert!(individuals.unwrap().contains("fido"));
    }

    #[test]
    fn an_xsd_range_reads_as_the_linkml_type_whose_uri_it_is() {
        for (local, linkml) in [
            ("string", "string"),
            ("integer", "integer"),
            ("int", "integer"),
            ("long", "integer"),
            ("short", "integer"),
            ("byte", "integer"),
            ("nonNegativeInteger", "integer"),
            ("boolean", "boolean"),
            ("float", "float"),
            ("double", "double"),
            ("decimal", "decimal"),
            ("date", "date"),
            ("dateTime", "datetime"),
            ("time", "time"),
            ("anyURI", "uri"),
            ("NCName", "ncname"),
            ("customType", "customType"),
        ] {
            assert_eq!(
                OwlReader::map_xsd_to_linkml(&format!("{}{local}", crate::primitives::XSD_NS)),
                linkml,
                "xsd:{local}"
            );
        }
    }

    #[test]
    fn owl_reader_roundtrip_class_count() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        // Verify we got the same number of classes as the direct parser
        let original = OwlReader::parse_ontology(&reference_ontology_path()).unwrap();
        assert_eq!(schema.classes.len(), original.classes.len());
    }

    #[test]
    fn owl_reader_roundtrip_property_count() {
        let reader = OwlReader::new();
        let schema = reader.read(&reference_ontology_path()).unwrap();

        // Verify we got the same number of properties as the direct parser
        let original = OwlReader::parse_ontology(&reference_ontology_path()).unwrap();
        assert_eq!(schema.slots.len(), original.properties.len());
    }

    #[test]
    fn from_owl_annotations_builds_typed_records_with_refs_and_literals() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/instance_graph.ttl");
        let schema = OwlReader::new().read(&fixture).expect("read fixture");
        let set = InstanceSet::from_owl_annotations(&schema);

        assert!(
            !set.is_empty(),
            "a schema with individuals yields a non-empty set"
        );
        assert_eq!(set.instances.len(), 3, "three individuals → three records");

        let wine = set
            .instances
            .iter()
            .find(|i| i.id == "chateauMorgon")
            .expect("wine instance");
        assert_eq!(wine.types, ["Wine"], "typed as its rdf:type class");
        // The object assertion is a typed reference (an edge), by target id.
        assert_eq!(wine.references.len(), 1);
        assert_eq!(wine.references[0].property, "from region");
        assert_eq!(wine.references[0].target, "beaujolais");
        // The datatype assertion is a literal, not a reference.
        assert_eq!(wine.literals, [("color".to_string(), "red".to_string())]);

        // An individual with no rdfs:label gets the capitalize-first label.
        let napa = set.instances.iter().find(|i| i.id == "napa").expect("napa");
        assert_eq!(napa.label, "Napa");
    }
}
