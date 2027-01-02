//! SHACL Writer
//!
//! Writes a SHACL shapes graph (Turtle) from the LinkML IR: one
//! `sh:NodeShape` per class with `sh:property` shapes mirroring each slot's
//! value constraints. A separate artifact from the OWL/TTL output — a
//! validation shapes file a SHACL engine consumes — built from the same
//! class/property IRIs (see `rdf_serializers::build_shacl_graph`).

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use sophia::api::serializer::TripleSerializer;
use sophia::turtle::serializer::turtle::{TurtleConfig, TurtleSerializer};

use crate::io::{IoError, IoResult, Writer};
use crate::linkml::SchemaDefinition;
use crate::rdf_serializers::{SH_NS, XSD_NS, build_shacl_graph, build_turtle_prefix_map};

/// Writer for a SHACL shapes graph in Turtle (.ttl) format.
pub struct ShaclWriter;

impl ShaclWriter {
    pub fn new() -> Self {
        Self
    }
}

impl Default for ShaclWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl Writer for ShaclWriter {
    fn write(&self, schema: &SchemaDefinition, output: &Path) -> IoResult<()> {
        let graph = build_shacl_graph(schema)?;

        crate::io::ensure_output_parent(output)?;
        let file = File::create(output).map_err(IoError::Io)?;
        let writer = BufWriter::new(file);

        // Same prefix-aware Turtle config the OWL writer uses, plus `sh:` and
        // `xsd:` declarations so the shapes graph reads in compact form.
        let config =
            TurtleConfig::new()
                .with_pretty(true)
                .with_own_prefix_map(build_turtle_prefix_map(
                    schema,
                    &[("sh", SH_NS), ("xsd", XSD_NS)],
                ));
        let mut serializer = TurtleSerializer::new_with_config(writer, config);

        serializer
            .serialize_graph(&graph)
            .map_err(|e| IoError::Write(format!("Turtle serialization failed: {e}")))?;

        Ok(())
    }

    fn format_id(&self) -> &str {
        "shacl"
    }

    /// The cross-format default (`unique_keys` has no SHACL Core form)
    /// plus this writer's own gap: a rule with no conditional-shape form —
    /// one-sided, an empty condition side, or a condition naming a slot
    /// the class doesn't have — dropped rather than emitted over a
    /// fabricated property IRI. Prose over the same data
    /// [`crate::rdf_serializers::shacl_skipped_rules`] exposes.
    fn projection_gaps(&self, schema: &SchemaDefinition) -> Vec<String> {
        let mut gaps = crate::io::unprojected_construct_gaps(schema, "shacl");
        gaps.extend(
            crate::rdf_serializers::shacl_skipped_rules(schema)
                .into_iter()
                .map(|s| {
                    format!(
                        "rule `{}` on class `{}` is not emitted as a SHACL shape: {}",
                        s.rule, s.class, s.reason
                    )
                }),
        );
        // SHACL Core's property-pair constraints (sh:equals, sh:disjoint,
        // sh:lessThan[OrEquals]) include no subset form, so a slot-level
        // `is_a` has no shape to land in — the shapes accept data the
        // native validator rejects, and that gap must be stated.
        gaps.extend(
            crate::diagnostics::slot_specializations(schema)
                .into_iter()
                .map(|(child, parent)| {
                    format!(
                        "slot `{child}` specializes `{parent}`, which SHACL Core cannot express — \
                     the emitted shapes do not enforce the subset"
                    )
                }),
        );
        gaps
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::Writer;
    use crate::linkml::{ClassDefinition, SlotDefinition};
    use std::fs;
    use tempfile::TempDir;

    /// Render `schema` through `ShaclWriter`, load the output into an
    /// independent `oxigraph` store, and return it — the same real-triple-
    /// store oracle the RDF writers use, applied to the shapes graph.
    fn render_to_store(schema: &SchemaDefinition) -> oxigraph::store::Store {
        let dir = TempDir::new().expect("temp dir");
        let out = dir.path().join("shapes.ttl");
        ShaclWriter::new().write(schema, &out).expect("write shacl");
        let ttl = fs::read_to_string(&out).expect("read shapes");
        load(oxigraph::io::RdfFormat::Turtle, &ttl)
    }

    use crate::rdf_serializers::RDF_NS;
    use crate::rdf_serializers::oracle::{ask, load, named_in, select};

    const SH: &str = "http://www.w3.org/ns/shacl#";
    const EX: &str = "http://example.org/test";

    /// A SPARQL pattern binding `?pre` and `?post` to the condition shapes
    /// of a rule on class `{EX}#{class}`: `sh:or ( [ sh:not ?pre ] ?post )`.
    fn rule_on(class: &str) -> String {
        format!("<{EX}#{class}> <{SH}or> ( [ <{SH}not> ?pre ] ?post ) .")
    }

    /// A slot-level `is_a` has no SHACL Core form, so the writer reports
    /// the drop as a projection gap instead of leaving the shapes silently
    /// weaker than the native validator.
    #[test]
    fn a_slot_specialization_is_reported_as_a_projection_gap() {
        let mut schema = SchemaDefinition::new("test");
        schema
            .slots
            .insert("anchors".to_string(), SlotDefinition::new("anchors"));
        let mut citations = SlotDefinition::new("citations");
        citations.is_a = Some("anchors".to_string());
        schema.slots.insert("citations".to_string(), citations);

        let gaps = crate::io::Writer::projection_gaps(&ShaclWriter::new(), &schema);
        assert!(
            gaps.iter()
                .any(|g| g.contains("citations") && g.contains("anchors")),
            "the inexpressible subset must be a stated gap; got: {gaps:?}"
        );
    }

    /// A slot typed only by the schema's `default_range` still gets its
    /// `sh:datatype` — loading materializes the default into the slot
    /// definition, so the shapes check what the schema actually declares.
    #[test]
    fn a_default_ranged_slot_carries_its_datatype() {
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        schema.default_range = Some("string".to_string());
        let mut item = ClassDefinition::new("Item");
        item.class_uri = Some(format!("{EX}#Item"));
        item.attributes
            .insert("question".to_string(), SlotDefinition::new("question"));
        schema.classes.insert("Item".to_string(), item);
        crate::linkml_resolve::materialize_default_range(&mut schema);

        let store = render_to_store(&schema);
        assert!(
            ask(
                &store,
                &format!(
                    "PREFIX sh: <{SH}> ASK {{ ?ps sh:path <{EX}#question> ; \
                     sh:datatype <http://www.w3.org/2001/XMLSchema#string> }}"
                )
            ),
            "the defaulted slot's shape should carry xsd:string"
        );
    }

    /// An enum-ranged slot's shape closes the value set with `sh:in`,
    /// listing the value IRIs exactly as the A-box asserts them — the
    /// derived `{enumIRI}/{key}` form, or the `meaning:` IRI when one is
    /// declared. Without this, data carrying an invalid enum value
    /// validates clean, because the shape carries no constraint at all.
    #[test]
    fn enum_ranged_slot_closes_its_value_set_with_sh_in() {
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        schema
            .prefixes
            .insert("vocab".to_string(), "http://purl.org/vocab/".to_string());

        let mut color = crate::linkml::EnumDefinition::new("Color");
        color.permissible_values.insert(
            "red".to_string(),
            crate::linkml::PermissibleValue {
                text: "red".to_string(),
                description: None,
                meaning: None,
            },
        );
        color.permissible_values.insert(
            "white".to_string(),
            crate::linkml::PermissibleValue {
                text: "white".to_string(),
                description: None,
                meaning: Some("vocab:White".to_string()),
            },
        );
        schema.enums.insert("Color".to_string(), color);

        let mut wine = ClassDefinition::new("Wine");
        wine.class_uri = Some(format!("{EX}#Wine"));
        let mut slot = SlotDefinition::new("color");
        slot.range = Some("Color".to_string());
        wine.attributes.insert("color".to_string(), slot);
        schema.classes.insert("Wine".to_string(), wine);

        let store = render_to_store(&schema);

        // The list members are reachable from the property shape via
        // `sh:in` then list traversal; each expected IRI must be present.
        for value_iri in [
            format!("{EX}#Color/red"),
            "http://purl.org/vocab/White".to_string(),
        ] {
            assert!(
                ask(
                    &store,
                    &format!(
                        "PREFIX sh: <{SH}> \
                         PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> \
                         ASK {{ ?ps sh:path <{EX}#color> ; \
                                sh:in/rdf:rest*/rdf:first <{value_iri}> }}"
                    )
                ),
                "sh:in should list <{value_iri}>"
            );
        }
        // The list is closed: exactly two members.
        assert!(
            !ask(
                &store,
                &format!(
                    "PREFIX sh: <{SH}> \
                     PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> \
                     ASK {{ ?ps sh:path <{EX}#color> ; \
                            sh:in/rdf:rest/rdf:rest/rdf:first ?third }}"
                )
            ),
            "the sh:in list should have exactly two members"
        );
        // No fabricated datatype rides along with the closed set.
        assert!(
            !ask(
                &store,
                &format!(
                    "PREFIX sh: <{SH}> \
                     ASK {{ ?ps sh:path <{EX}#color> ; sh:datatype ?dt }}"
                )
            ),
            "an enum range must not also emit sh:datatype"
        );
    }

    /// The terms are the ones a record states: an IRI where the property
    /// ranges over the enum's class, and text where it holds literals.
    #[test]
    fn an_enum_that_lists_no_values_binds_the_kind_of_term_alone() {
        let schema: SchemaDefinition = serde_norway::from_str(&format!(
            "\
name: s
id: {EX}
enums:
  Open: {{}}
  Shut: {{permissible_values: {{only: {{}}}}}}
classes:
  Parcel:
    attributes:
      shut: {{range: Shut, slot_uri: '{EX}#shut', pattern: '^o'}}
      held: {{range: Open, slot_uri: '{EX}#held', pattern: '^o'}}
      either: {{slot_uri: '{EX}#either', any_of: [{{range: Open}}, {{range: integer}}]}}
      text: {{slot_uri: '{EX}#text', any_of: [{{range: Shut, pattern: '^o'}}, {{range: integer}}]}}
"
        ))
        .expect("schema");

        let store = render_to_store(&schema);

        for (claim, pattern) in [
            (
                "an IRI",
                format!("?ps sh:path <{EX}#held> ; sh:nodeKind sh:IRI"),
            ),
            (
                "text, in a union with a number",
                format!(
                    "?ps sh:path <{EX}#either> ; sh:or/<{RDF_NS}rest>*/<{RDF_NS}first>/sh:datatype \
                     <http://www.w3.org/2001/XMLSchema#string>"
                ),
            ),
            (
                "a pattern on text",
                format!(
                    "?ps sh:path <{EX}#text> ; sh:or/<{RDF_NS}rest>*/<{RDF_NS}first> ?member . \
                     ?member sh:in ?values ; sh:pattern '^o'"
                ),
            ),
        ] {
            assert!(
                ask(&store, &format!("PREFIX sh: <{SH}> ASK {{ {pattern} }}")),
                "{claim}"
            );
        }
        for (pattern, why) in [
            (
                format!("?ps <{SH}path> <{EX}#held> ; <{SH}in> ?values"),
                "there is no set to close",
            ),
            (
                format!("?ps <{SH}path> ?path ; <{SH}pattern> ?pattern"),
                "a pattern would test the IRI, not the value it names",
            ),
        ] {
            assert!(!ask(&store, &format!("ASK {{ {pattern} }}")), "{why}");
        }
    }

    /// An `sh:in` beside a condition's `sh:hasValue` would leave a
    /// precondition nothing can satisfy, so the rule would never apply.
    #[test]
    fn a_rule_condition_on_an_enum_slot_names_the_value_and_leaves_the_set_open() {
        use crate::linkml::{ClassRule, RuleConditions, SlotCondition};

        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        // `Mood` permits what `Verdict` does not, and no slot ranges on it.
        for (name, values) in [
            ("Verdict", &["good", "poor", "3"][..]),
            ("Mood", &["poor", "awful"]),
        ] {
            let mut permitting = crate::linkml::EnumDefinition::new(name);
            for v in values {
                permitting.permissible_values.insert(
                    v.to_string(),
                    crate::linkml::PermissibleValue {
                        text: v.to_string(),
                        description: None,
                        meaning: None,
                    },
                );
            }
            schema.enums.insert(name.to_string(), permitting);
        }

        let mut class = ClassDefinition::new("Assessment");
        class.class_uri = Some(format!("{EX}#Assessment"));
        let mut verdict = SlotDefinition::new("verdict");
        verdict.range = Some("Verdict".to_string());
        class.attributes.insert("verdict".to_string(), verdict);
        let mut note = SlotDefinition::new("note");
        note.range = Some("string".to_string());
        class.attributes.insert("note".to_string(), note);

        let condition = |init: fn(&mut SlotCondition)| {
            let mut c = SlotCondition::default();
            init(&mut c);
            c
        };
        let post = RuleConditions {
            slot_conditions: [("note".to_string(), condition(|c| c.required = true))]
                .into_iter()
                .collect(),
            any_of: Vec::new(),
        };
        // `poor` is a value the slot's enum permits and `awful` one it does
        // not; `3` is permitted, and named by a number.
        let equals_string = |value: &str| SlotCondition {
            equals_string: Some(value.to_string()),
            ..Default::default()
        };
        let equals_three = SlotCondition {
            equals_number: Some(3.0),
            ..Default::default()
        };
        for (value, equals) in [
            ("poor", equals_string("poor")),
            ("awful", equals_string("awful")),
            ("3", equals_three),
        ] {
            class.rules.push(ClassRule {
                title: Some(format!("{value} needs a note")),
                description: None,
                preconditions: Some(RuleConditions {
                    slot_conditions: [("verdict".to_string(), equals)].into_iter().collect(),
                    any_of: Vec::new(),
                }),
                postconditions: Some(post.clone()),
            });
        }
        schema.classes.insert("Assessment".to_string(), class);

        let store = render_to_store(&schema);

        assert_eq!(
            select(
                &store,
                &format!(
                    "SELECT ?v WHERE {{ ?s <{SH}path> <{EX}#verdict> ; <{SH}hasValue> ?v \
                     FILTER(isIRI(?v)) }}"
                )
            ),
            [format!("{EX}#Verdict/3"), format!("{EX}#Verdict/poor")],
            "a condition on a value the slot's enum permits, given as a string or a number, \
             names that enum's IRI for it, which is what a record states"
        );
        assert!(
            ask(
                &store,
                &format!("ASK {{ ?s <{SH}path> <{EX}#verdict> ; <{SH}hasValue> \"awful\" }}")
            ),
            "a value the enum does not permit stays the string a record would carry"
        );

        // The slot's own property shape closes the set.
        assert!(
            ask(
                &store,
                &format!(
                    "PREFIX sh: <{SH}> ASK {{ \
                       <{EX}#Assessment> sh:property ?ps . \
                       ?ps sh:path <{EX}#verdict> ; sh:in ?list }}"
                )
            ),
            "the class-level property shape should carry sh:in"
        );
        // No shape carries both a hasValue and a closed set — the
        // unsatisfiable combination.
        assert!(
            !ask(
                &store,
                &format!("PREFIX sh: <{SH}> ASK {{ ?s sh:hasValue ?v ; sh:in ?list }}")
            ),
            "no shape may carry sh:hasValue and sh:in together"
        );
    }

    /// The writer owns its full gap story: the cross-format unprojected
    /// diagnostic (`unique_keys` has no SHACL Core form) plus its own
    /// dropped-rule diagnostic, one warning each, through one surface.
    #[test]
    fn projection_gaps_reports_unique_keys_and_dropped_rules() {
        let mut schema = SchemaDefinition::new("s");
        let mut keyed = ClassDefinition::new("Keyed");
        let mut slot = SlotDefinition::new("code");
        slot.range = Some("string".to_string());
        keyed.attributes.insert("code".to_string(), slot);
        keyed.unique_keys.insert(
            "k".to_string(),
            crate::linkml::UniqueKey {
                unique_key_slots: vec!["code".to_string()],
                description: None,
            },
        );
        // A one-sided rule has no SHACL shape form and is dropped.
        keyed.rules.push(crate::linkml::ClassRule {
            title: None,
            description: None,
            preconditions: None,
            postconditions: None,
        });
        schema.classes.insert("Keyed".to_string(), keyed);

        let gaps = ShaclWriter::new().projection_gaps(&schema);
        assert!(
            gaps.iter()
                .any(|g| g.contains("unique_keys") && g.contains("Keyed")),
            "the unprojected-construct warning should come through; got: {gaps:#?}"
        );
        let expected_rule = {
            let s = &crate::rdf_serializers::shacl_skipped_rules(&schema)[0];
            format!(
                "rule `{}` on class `{}` is not emitted as a SHACL shape: {}",
                s.rule, s.class, s.reason
            )
        };
        assert!(
            gaps.contains(&expected_rule),
            "the dropped-rule warning should come through verbatim; got: {gaps:#?}"
        );
    }

    fn schema_with_constrained_class() -> SchemaDefinition {
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());

        let mut provider = ClassDefinition::new("Provider");
        provider.class_uri = Some(format!("{EX}#Provider"));
        schema.classes.insert("Provider".to_string(), provider);

        let mut deployment = ClassDefinition::new("Deployment");
        deployment.class_uri = Some(format!("{EX}#Deployment"));
        // A required, patterned string.
        let mut code = SlotDefinition::new("code");
        code.range = Some("string".to_string());
        code.required = Some(true);
        code.pattern = Some("^[A-Z]+$".to_string());
        deployment.attributes.insert("code".to_string(), code);
        // A value-bounded float.
        let mut ratio = SlotDefinition::new("ratio");
        ratio.range = Some("float".to_string());
        ratio.minimum_value = Some(0.0);
        ratio.maximum_value = Some(1.0);
        deployment.attributes.insert("ratio".to_string(), ratio);
        // A single-valued class reference.
        let mut on_provider = SlotDefinition::new("on_provider");
        on_provider.range = Some("Provider".to_string());
        deployment
            .attributes
            .insert("on_provider".to_string(), on_provider);
        schema.classes.insert("Deployment".to_string(), deployment);
        schema
    }

    #[test]
    fn shacl_writer_format_id_is_shacl() {
        assert_eq!(ShaclWriter::new().format_id(), "shacl");
    }

    #[test]
    fn output_uses_the_sh_prefix_in_compact_form() {
        // The prefix map must actually reach the serializer — without it the
        // shapes graph emits verbose full `<...shacl#NodeShape>` IRIs instead
        // of compact `sh:NodeShape`. Proves `build_prefix_map`'s output is
        // wired in and non-empty.
        let dir = TempDir::new().unwrap();
        let out = dir.path().join("shapes.ttl");
        ShaclWriter::new()
            .write(&schema_with_constrained_class(), &out)
            .unwrap();
        let ttl = fs::read_to_string(&out).unwrap();
        assert!(
            ttl.contains("sh:NodeShape"),
            "expected compact `sh:` form (so the sh: prefix is declared); got:\n{ttl}"
        );
    }

    #[test]
    fn a_class_is_its_own_node_shape() {
        // gen-shacl gives a mixin a shape too; the OWL output makes each mixing
        // class a subclass of it, so merged with the ontology it targets them.
        let mut schema = schema_with_constrained_class();
        let mut thing = ClassDefinition::new("Thing");
        thing.r#abstract = true;
        let mut tagged = ClassDefinition::new("Tagged");
        tagged.mixin = true;
        let mut book = ClassDefinition::new("Book");
        book.is_a = Some("Thing".to_string());
        book.mixins = vec!["Tagged".to_string()];
        for mut class in [thing, tagged, book] {
            class.class_uri = Some(format!("{EX}#{}", class.name));
            schema.classes.insert(class.name.clone(), class);
        }
        let store = render_to_store(&schema);
        let classes = ["Provider", "Deployment", "Thing", "Tagged", "Book"];
        for name in classes {
            assert!(
                ask(
                    &store,
                    &format!(
                        "ASK {{ <{EX}#{name}> a <{SH}NodeShape> ; <{SH}targetClass> <{EX}#{name}> }}"
                    )
                ),
                "{name} must be a NodeShape targeting itself"
            );
        }
        let class_iris = classes.map(|name| format!("<{EX}#{name}>")).join(", ");
        assert!(
            !ask(
                &store,
                &format!("ASK {{ ?s a <{SH}NodeShape> FILTER(?s NOT IN ({class_iris})) }}")
            ),
            "every node shape must be a class IRI, none minted beside it"
        );
    }

    /// `class`'s node shape's `sh:closed` values, how many
    /// `sh:ignoredProperties` lists it has, and their members, each IRI
    /// written without `{EX}#` when it has it.
    fn closure(store: &oxigraph::store::Store, class: &str) -> (Vec<String>, usize, Vec<String>) {
        let shape = format!("<{EX}#{class}>");
        let closed = select(
            store,
            &format!("SELECT ?v WHERE {{ {shape} <{SH}closed> ?v }}"),
        );
        let lists = select(
            store,
            &format!("SELECT ?v WHERE {{ {shape} <{SH}ignoredProperties> ?v }}"),
        );
        let local = format!("{EX}#");
        let mut ignored: Vec<String> = select(
            store,
            &format!(
                "SELECT ?v WHERE {{ {shape} <{SH}ignoredProperties>/<{RDF_NS}rest>*/<{RDF_NS}first> ?v }}"
            ),
        )
        .into_iter()
        .map(|iri| iri.strip_prefix(&local).map_or(iri.clone(), str::to_string))
        .collect();
        ignored.sort();
        (closed, lists.len(), ignored)
    }

    #[test]
    fn a_concrete_class_is_closed_and_an_abstract_class_or_mixin_is_not() {
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let class = |name: &str, slot: &str| {
            let mut class = ClassDefinition::new(name);
            class.class_uri = Some(format!("{EX}#{name}"));
            let mut def = SlotDefinition::new(slot);
            def.slot_uri = Some(format!("{EX}#{slot}"));
            class.attributes.insert(slot.to_string(), def);
            class
        };
        let mut thing = class("Thing", "id");
        thing.r#abstract = true;
        let mut item = class("Item", "name");
        item.is_a = Some("Thing".to_string());
        let mut book = class("Book", "pages");
        book.is_a = Some("Item".to_string());
        book.mixins = vec!["Tagged".to_string(), "Stamped".to_string()];
        let mut tagged = class("Tagged", "tag");
        tagged.mixin = true;
        // A concrete class used as a mixin: the OWL makes Book its subclass,
        // so its shape must admit Book's slots (gen-shacl's rejects them).
        let stamped = class("Stamped", "stamp");
        // Two classes sharing one IRI share one shape, with one closure,
        // and the OWL puts both under the parent only one of them names.
        let mut person = class("Person", "nickname");
        person.class_uri = Some(format!("{EX}#Agent"));
        person.is_a = Some("Item".to_string());
        // Android sorts before Person, so a closure that let the last class
        // decide would close Agent. As Person's subclass at Person's IRI, it
        // makes Agent a subclass of itself in the OWL.
        let mut android = class("Android", "serial");
        android.class_uri = Some(format!("{EX}#Agent"));
        android.r#abstract = true;
        android.is_a = Some("Person".to_string());
        // `subclass_of` is `rdfs:subClassOf` too, whatever IRI it names.
        let mut gadget = class("Gadget", "volts");
        gadget.subclass_of = Some(format!("{EX}#Stamped"));
        for class in [thing, item, book, tagged, stamped, person, android, gadget] {
            schema.classes.insert(class.name.clone(), class);
        }
        let store = render_to_store(&schema);
        let rdf_type = format!("{RDF_NS}type");
        let ignoring = |slots: &[&str]| {
            let mut all: Vec<String> = slots.iter().map(|s| s.to_string()).collect();
            all.push(rdf_type.clone());
            all.sort();
            all
        };
        for (class, closed, ignored) in [
            (
                "Thing",
                "false",
                ignoring(&["name", "nickname", "pages", "serial", "stamp", "tag"]),
            ),
            (
                "Item",
                "true",
                ignoring(&["nickname", "pages", "serial", "stamp", "tag"]),
            ),
            ("Book", "true", ignoring(&[])),
            (
                "Tagged",
                "false",
                ignoring(&["id", "name", "pages", "stamp"]),
            ),
            (
                "Stamped",
                "true",
                ignoring(&["id", "name", "pages", "tag", "volts"]),
            ),
            ("Agent", "false", ignoring(&[])),
            ("Gadget", "true", ignoring(&[])),
        ] {
            assert_eq!(
                closure(&store, class),
                (vec![closed.to_string()], 1, ignored),
                "{class}: one sh:closed, and one sh:ignoredProperties listing rdf:type and the \
                 slots only the classes the OWL puts under it (through is_a, mixins, \
                 subclass_of, or a shared IRI) carry"
            );
        }
    }

    #[test]
    fn a_class_from_another_vocabulary_mints_nothing_there() {
        const SDO: &str = "http://schema.org/";
        let mut schema = schema_with_constrained_class();
        let mut person = ClassDefinition::new("Person");
        person.class_uri = Some(format!("{SDO}Person"));
        let mut name = SlotDefinition::new("name");
        name.required = Some(true);
        person.attributes.insert("name".to_string(), name);
        schema.classes.insert("Person".to_string(), person);
        let store = render_to_store(&schema);
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ <{SDO}Person> a <{SH}NodeShape> ; <{SH}targetClass> <{SDO}Person> ; \
                     <{SH}property> [ <{SH}path> <{EX}#name> ; <{SH}minCount> 1 ] }}"
                )
            ),
            "the shape must sit at the class_uri and carry the class's property shapes"
        );
        assert_eq!(
            named_in(&store, SDO),
            ["Person"],
            "the shapes must name no IRI in schema.org but the class itself"
        );
    }

    #[test]
    fn base_slot_constraints_project_to_property_shapes() {
        let store = render_to_store(&schema_with_constrained_class());

        // required → sh:minCount 1, plus sh:pattern, on the `code` property shape.
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ <{EX}#Deployment> <{SH}property> ?p . \
                     ?p <{SH}path> <{EX}#code> ; <{SH}minCount> 1 ; <{SH}pattern> \"^[A-Z]+$\" }}"
                )
            ),
            "required+pattern must project to sh:minCount + sh:pattern"
        );
        // value bounds → sh:minInclusive / sh:maxInclusive on `ratio`.
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ ?p <{SH}path> <{EX}#ratio> ; <{SH}minInclusive> ?lo ; <{SH}maxInclusive> ?hi }}"
                )
            ),
            "value bounds must project to sh:minInclusive/maxInclusive"
        );
        // class-valued range → sh:class the target class IRI.
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ ?p <{SH}path> <{EX}#on_provider> ; <{SH}class> <{EX}#Provider> }}"
                )
            ),
            "a class-range slot must project to sh:class"
        );
    }

    /// A class with the canonical conditional rule: when `status` =
    /// `actual`, `region` is required.
    fn schema_with_conditional_rule() -> SchemaDefinition {
        use crate::linkml::{ClassRule, RuleConditions, SlotCondition};
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());

        let mut deployment = ClassDefinition::new("Deployment");
        deployment.class_uri = Some(format!("{EX}#Deployment"));
        let mut status = SlotDefinition::new("status");
        status.range = Some("string".to_string());
        deployment.attributes.insert("status".to_string(), status);
        let mut region = SlotDefinition::new("region");
        region.range = Some("string".to_string());
        deployment.attributes.insert("region".to_string(), region);

        deployment.rules.push(ClassRule {
            title: Some("actual-needs-region".to_string()),
            description: None,
            preconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "status".to_string(),
                    SlotCondition {
                        equals_string: Some("actual".to_string()),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
            postconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "region".to_string(),
                    SlotCondition {
                        required: true,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
        });
        schema.classes.insert("Deployment".to_string(), deployment);
        schema
    }

    /// A rule schema with one custom pre/post pair on a two-slot class.
    fn schema_with_rule(
        pre: crate::linkml::RuleConditions,
        post: crate::linkml::RuleConditions,
    ) -> SchemaDefinition {
        use crate::linkml::ClassRule;
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let mut image = ClassDefinition::new("Image");
        image.class_uri = Some(format!("{EX}#Image"));
        for slot in ["verdict", "approved_by"] {
            let mut sd = SlotDefinition::new(slot);
            sd.range = Some("string".to_string());
            image.attributes.insert(slot.to_string(), sd);
        }
        image.rules.push(ClassRule {
            title: Some("decided-needs-approver".to_string()),
            description: None,
            preconditions: Some(pre),
            postconditions: Some(post),
        });
        schema.classes.insert("Image".to_string(), image);
        schema
    }

    fn required_approved_by() -> crate::linkml::RuleConditions {
        use crate::linkml::{RuleConditions, SlotCondition};
        RuleConditions {
            any_of: Vec::new(),
            slot_conditions: [(
                "approved_by".to_string(),
                SlotCondition {
                    required: true,
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        }
    }

    #[test]
    fn value_presence_present_projects_to_min_count_one() {
        use crate::linkml::{RuleConditions, SlotCondition, ValuePresence};
        let schema = schema_with_rule(
            RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "verdict".to_string(),
                    SlotCondition {
                        value_presence: Some(ValuePresence::Present),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            },
            required_approved_by(),
        );
        assert!(
            crate::rdf_serializers::shacl_skipped_rules(&schema).is_empty(),
            "a value_presence rule must project, not skip"
        );
        let store = render_to_store(&schema);
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ {} ?pre <{SH}property> [ <{SH}path> <{EX}#verdict> ; \
                     <{SH}minCount> 1 ] }}",
                    rule_on("Image")
                ),
            ),
            "PRESENT is `at least one value`: sh:minCount 1"
        );
    }

    #[test]
    fn value_presence_absent_projects_to_max_count_zero() {
        use crate::linkml::{RuleConditions, SlotCondition, ValuePresence};
        let schema = schema_with_rule(
            RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "verdict".to_string(),
                    SlotCondition {
                        value_presence: Some(ValuePresence::Absent),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            },
            required_approved_by(),
        );
        let store = render_to_store(&schema);
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ {} ?pre <{SH}property> [ <{SH}path> <{EX}#verdict> ; \
                     <{SH}maxCount> 0 ] }}",
                    rule_on("Image")
                ),
            ),
            "ABSENT is `no values`: sh:maxCount 0"
        );
    }

    #[test]
    fn slot_any_of_projects_to_sh_or_of_alternatives() {
        use crate::linkml::{RuleConditions, SlotCondition};
        let schema = schema_with_rule(
            RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "verdict".to_string(),
                    SlotCondition {
                        any_of: vec![
                            SlotCondition {
                                equals_string: Some("approved".to_string()),
                                ..Default::default()
                            },
                            SlotCondition {
                                equals_string: Some("rejected".to_string()),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            },
            required_approved_by(),
        );
        assert!(
            crate::rdf_serializers::shacl_skipped_rules(&schema).is_empty(),
            "a slot any_of rule must project, not skip"
        );
        let store = render_to_store(&schema);
        // The verdict property shape carries sh:or over two alternatives,
        // one per allowed value.
        assert!(
            ask(
                &store,
                &format!(
                    "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\n\
                     ASK {{ {} ?pre <{SH}property> ?ps .\n\
                           ?ps <{SH}path> <{EX}#verdict> ; <{SH}or> ?l .\n\
                           ?l rdf:rest*/rdf:first ?a . ?a <{SH}hasValue> \"approved\" .\n\
                           ?l rdf:rest*/rdf:first ?b . ?b <{SH}hasValue> \"rejected\" }}",
                    rule_on("Image")
                ),
            ),
            "each alternative value becomes an sh:or member with sh:hasValue"
        );
    }

    #[test]
    fn rule_level_any_of_projects_alternative_condition_sets() {
        use crate::linkml::{RuleConditions, SlotCondition};
        let schema = schema_with_rule(
            RuleConditions {
                slot_conditions: Default::default(),
                any_of: vec![
                    RuleConditions {
                        any_of: Vec::new(),
                        slot_conditions: [(
                            "verdict".to_string(),
                            SlotCondition {
                                equals_string: Some("approved".to_string()),
                                ..Default::default()
                            },
                        )]
                        .into_iter()
                        .collect(),
                    },
                    RuleConditions {
                        any_of: Vec::new(),
                        slot_conditions: [(
                            "verdict".to_string(),
                            SlotCondition {
                                equals_string: Some("rejected".to_string()),
                                ..Default::default()
                            },
                        )]
                        .into_iter()
                        .collect(),
                    },
                ],
            },
            required_approved_by(),
        );
        assert!(
            crate::rdf_serializers::shacl_skipped_rules(&schema).is_empty(),
            "a rule whose precondition is only any_of must project, not skip"
        );
        let store = render_to_store(&schema);
        // The precondition node shape is an sh:or over alternative
        // condition-set shapes, each carrying its own property shape.
        assert!(
            ask(
                &store,
                &format!(
                    "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\n\
                     ASK {{ {} ?pre <{SH}or> ?l .\n\
                           ?l rdf:rest*/rdf:first ?alt0 .\n\
                           ?alt0 <{SH}property> ?p0 . ?p0 <{SH}hasValue> \"approved\" .\n\
                           ?l rdf:rest*/rdf:first ?alt1 .\n\
                           ?alt1 <{SH}property> ?p1 . ?p1 <{SH}hasValue> \"rejected\" }}",
                    rule_on("Image")
                ),
            ),
            "alternative condition sets become sh:or members with their own property shapes"
        );
    }

    #[test]
    fn a_condition_with_neither_slots_nor_alternatives_still_skips() {
        use crate::linkml::RuleConditions;
        let schema = schema_with_rule(
            RuleConditions {
                slot_conditions: Default::default(),
                any_of: Vec::new(),
            },
            required_approved_by(),
        );
        let skipped = crate::rdf_serializers::shacl_skipped_rules(&schema);
        assert_eq!(
            skipped.len(),
            1,
            "an empty condition side has no shape form"
        );
    }

    #[test]
    fn a_rule_projects_pre_and_post_condition_shapes() {
        let store = render_to_store(&schema_with_conditional_rule());
        // Precondition matcher: status must have value "actual".
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ {} ?pre <{SH}property> ?p . \
                     ?p <{SH}path> <{EX}#status> ; <{SH}hasValue> \"actual\" }}",
                    rule_on("Deployment")
                )
            ),
            "precondition should project equals_string → sh:hasValue"
        );
        // Postcondition: region required → sh:minCount 1.
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ {} ?post <{SH}property> ?p . \
                     ?p <{SH}path> <{EX}#region> ; <{SH}minCount> 1 }}",
                    rule_on("Deployment")
                )
            ),
            "postcondition should project required → sh:minCount 1"
        );
        assert!(
            !ask(
                &store,
                &format!(
                    "ASK {{ {} {{ ?pre <{SH}property>/<{SH}maxCount> ?max }} UNION \
                     {{ ?post <{SH}property>/<{SH}maxCount> ?max }} }}",
                    rule_on("Deployment")
                )
            ),
            "a condition on a single-valued slot bounds its count only where it says so"
        );
    }

    #[test]
    fn a_rule_wires_the_conditional_as_sh_or_not_pre_post() {
        let store = render_to_store(&schema_with_conditional_rule());
        const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
        // The class shape carries sh:or of a 2-element list: [sh:not pre], post.
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ \
                     <{EX}#Deployment> ^<{SH}targetClass> ?shape . \
                     ?shape <{SH}or> ?l0 . \
                     ?l0 <{RDF}first> ?notpre ; <{RDF}rest> ?l1 . \
                     ?notpre <{SH}not> ?pre . \
                     ?l1 <{RDF}first> ?post ; <{RDF}rest> <{RDF}nil> . \
                     ?pre <{SH}property> [ <{SH}path> <{EX}#status> ] . \
                     ?post <{SH}property> [ <{SH}path> <{EX}#region> ] \
                     }}"
                )
            ),
            "the rule must wire sh:or ( [sh:not pre] post ) as an RDF list"
        );
    }

    #[test]
    fn cardinality_projects_to_min_and_max_count() {
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let mut holder = ClassDefinition::new("Holder");
        holder.class_uri = Some(format!("{EX}#Holder"));
        schema.classes.insert("Holder".to_string(), holder);
        let mut thing = ClassDefinition::new("Thing");
        thing.class_uri = Some(format!("{EX}#Thing"));
        let mut slot = |name: &str, range: &str, init: fn(&mut SlotDefinition)| {
            let mut def = SlotDefinition::new(name);
            def.range = Some(range.to_string());
            init(&mut def);
            thing.attributes.insert(name.to_string(), def);
        };
        slot("tags", "string", |s| {
            s.minimum_cardinality = Some(1);
            s.maximum_cardinality = Some(5);
        });
        slot("id", "string", |s| s.identifier = true);
        slot("name", "string", |_| {});
        slot("holder", "Holder", |_| {});
        slot("notes", "string", |s| s.multivalued = Some(true));
        slot("holders", "Holder", |s| s.multivalued = Some(true));
        slot("pair", "string", |s| {
            s.multivalued = Some(true);
            s.maximum_cardinality = Some(2);
        });
        slot("none", "string", |s| s.maximum_cardinality = Some(0));
        schema.classes.insert("Thing".to_string(), thing);

        let store = render_to_store(&schema);
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ ?p <{SH}path> <{EX}#tags> ; <{SH}minCount> 1 ; <{SH}maxCount> 5 }}"
                )
            ),
            "cardinality must project to sh:minCount/sh:maxCount"
        );
        for (slot, max) in [
            ("tags", vec!["5"]),
            ("id", vec!["1"]),
            ("name", vec!["1"]),
            ("holder", vec!["1"]),
            ("notes", vec![]),
            ("holders", vec![]),
            ("pair", vec!["2"]),
            ("none", vec!["0"]),
        ] {
            assert_eq!(
                select(
                    &store,
                    &format!(
                        "SELECT ?v WHERE {{ <{EX}#Thing> <{SH}property> \
                         [ <{SH}path> <{EX}#{slot}> ; <{SH}maxCount> ?v ] }}"
                    )
                ),
                max,
                "{slot}: a single-valued slot holds at most one value whatever its range, \
                 as gen-shacl bounds each, and any slot with a maximum_cardinality that many"
            );
        }
    }

    /// LinkML's validator binds each branch's facets, and a range beside
    /// the union unless it is the default range, as
    /// `conformance/probe_property_shapes.py` records.
    #[test]
    fn a_slot_any_of_is_an_sh_or_with_one_member_per_branch() {
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        schema.default_range = Some("string".to_string());
        // A record of `Crate` is cited by an integer.
        let mut crate_class = ClassDefinition::new("Crate");
        crate_class.class_uri = Some(format!("{EX}#Crate"));
        let mut id = SlotDefinition::new("id");
        id.identifier = true;
        id.range = Some("integer".to_string());
        crate_class.attributes.insert("id".to_string(), id);
        schema.classes.insert("Crate".to_string(), crate_class);
        // A record of `Load` has no identifier to be cited by.
        let mut uncited = ClassDefinition::new("Load");
        uncited.class_uri = Some(format!("{EX}#Load"));
        schema.classes.insert("Load".to_string(), uncited);
        for (name, value) in [("Grade", "good"), ("Mood", "calm")] {
            let mut permitting = crate::linkml::EnumDefinition::new(name);
            permitting.permissible_values.insert(
                value.to_string(),
                crate::linkml::PermissibleValue::new(value),
            );
            schema.enums.insert(name.to_string(), permitting);
        }
        let branch = |range: Option<&str>, init: fn(&mut SlotDefinition)| {
            let mut def = SlotDefinition::new("branch");
            def.range = range.map(str::to_string);
            init(&mut def);
            def
        };
        let union = |name: &str, range: Option<&str>, branches: Vec<SlotDefinition>| {
            let mut def = SlotDefinition::new(name);
            def.range = range.map(str::to_string);
            def.any_of = branches;
            def
        };
        let ranged = |ranges: &[&str]| -> Vec<SlotDefinition> {
            ranges.iter().map(|r| branch(Some(r), |_| {})).collect()
        };
        let mut classes = union("classes", None, ranged(&["Crate", "Parcel"]));
        classes.multivalued = Some(true);
        let slots = [
            union(
                "mixed",
                None,
                vec![
                    branch(Some("Crate"), |_| {}),
                    branch(Some("integer"), |b| {
                        b.minimum_value = Some(1.0);
                        b.maximum_value = Some(9.0);
                    }),
                    branch(Some("Grade"), |_| {}),
                    branch(Some("string"), |b| b.pattern = Some("^x".to_string())),
                ],
            ),
            classes,
            union("inlined", None, ranged(&["Load", "string"])),
            union("enums", None, ranged(&["Grade", "Mood"])),
            union("graded", Some("Grade"), ranged(&["string", "Grade"])),
            union(
                "shaped",
                Some("string"),
                vec![
                    branch(None, |b| b.pattern = Some("^a".to_string())),
                    branch(None, |b| b.pattern = Some("^b".to_string())),
                ],
            ),
            union("defaulted", Some("string"), ranged(&["integer", "boolean"])),
            union("narrowed", Some("Crate"), ranged(&["Crate", "Parcel"])),
            union(
                "typed",
                Some("decimal"),
                vec![
                    branch(Some("integer"), |b| b.maximum_value = Some(3.0)),
                    branch(Some("decimal"), |b| b.minimum_value = Some(7.0)),
                ],
            ),
            union("restated", Some("integer"), ranged(&["integer", "string"])),
            union(
                "nested",
                None,
                vec![
                    union("inner", None, ranged(&["integer", "date"])),
                    branch(Some("boolean"), |_| {}),
                ],
            ),
            union("untyped", None, ranged(&["Zip", "integer"])),
        ];
        let mut parcel = ClassDefinition::new("Parcel");
        parcel.class_uri = Some(format!("{EX}#Parcel"));
        for slot in slots {
            parcel.attributes.insert(slot.name.clone(), slot);
        }
        schema.classes.insert("Parcel".to_string(), parcel);

        let dir = TempDir::new().expect("temp dir");
        let out = dir.path().join("shapes.ttl");
        ShaclWriter::new()
            .write(&schema, &out)
            .expect("write shacl");
        let shapes = fs::read_to_string(&out).expect("read shapes");
        let store = load(oxigraph::io::RdfFormat::Turtle, &shapes);
        let datatype = |name: &str| format!("<{SH}datatype> <{XSD_NS}{name}>");
        let class = |name: &str| format!("<{SH}class> <{EX}#{name}>");
        let none = |predicate: &str| format!("FILTER NOT EXISTS {{ ?ps <{SH}{predicate}> ?any }}");
        let member = format!("?ps <{SH}or>/<{RDF_NS}rest>*/<{RDF_NS}first>");
        for (slot, claim, shape) in [
            (
                "mixed",
                "a union with a scalar branch holds literals, so a class is a record inlined \
                 there or the datatype its records are cited by and an enum its values' names, \
                 each branch keeps its own facets, and a single-valued union is bounded on the \
                 property shape",
                format!(
                    "?ps <{SH}maxCount> 1 ; <{SH}or> ( [ {} ] [ {} ] \
                     [ {} ; <{SH}minInclusive> ?min ; <{SH}maxInclusive> ?max ] \
                     [ <{SH}in> ( \"good\" ) ] [ {} ; <{SH}pattern> \"^x\" ] ) \
                     FILTER(?min = 1 && ?max = 9)",
                    class("Crate"),
                    datatype("integer"),
                    datatype("integer"),
                    datatype("string"),
                ),
            ),
            (
                "inlined",
                "a class with no identifier is cited by no literal, so it is one member",
                format!(
                    "?ps <{SH}or> ( [ {} ] [ {} ] )",
                    class("Load"),
                    datatype("string"),
                ),
            ),
            (
                "classes",
                "a union of classes holds IRIs, and a multivalued union is not bounded",
                format!(
                    "?ps <{SH}or> ( [ {} ] [ {} ] ) {}",
                    class("Crate"),
                    class("Parcel"),
                    none("maxCount"),
                ),
            ),
            (
                "enums",
                "a union of enums holds its values' IRIs",
                format!(
                    "?ps <{SH}or> ( [ <{SH}in> ( <{EX}#Grade/good> ) ] \
                     [ <{SH}in> ( <{EX}#Mood/calm> ) ] )"
                ),
            ),
            (
                "graded",
                "an enum for the slot's own range makes its values IRIs, whatever the branches",
                format!(
                    "?ps <{SH}in> ( <{EX}#Grade/good> ) ; \
                     <{SH}or> ( [ {} ] [ <{SH}in> ( <{EX}#Grade/good> ) ] )",
                    datatype("string"),
                ),
            ),
            (
                "shaped",
                "a union of facets alone is members of its facets, with no default range",
                format!(
                    "?ps <{SH}or> ( [ <{SH}pattern> \"^a\" ] [ <{SH}pattern> \"^b\" ] ) {}",
                    none("datatype"),
                ),
            ),
            (
                "defaulted",
                "the default range beside a union does not bind",
                format!(
                    "?ps <{SH}or> ( [ {} ] [ {} ] ) {}",
                    datatype("integer"),
                    datatype("boolean"),
                    none("datatype"),
                ),
            ),
            (
                "narrowed",
                "any other range beside a union binds as well",
                format!(
                    "?ps {} ; <{SH}or> ( [ {} ] [ {} ] )",
                    class("Crate"),
                    class("Crate"),
                    class("Parcel"),
                ),
            ),
            (
                "typed",
                "a literal has one datatype, so a member under a range that states one keeps \
                 its facets and states none",
                format!(
                    "?ps {} ; <{SH}or> ( [ <{SH}maxInclusive> ?max ] [ <{SH}minInclusive> ?min ] ) \
                     FILTER(?max = 3 && ?min = 7) \
                     FILTER NOT EXISTS {{ {member}/<{SH}datatype> ?any }}",
                    datatype("decimal"),
                ),
            ),
            (
                "restated",
                "a union with a member that asks nothing is met by every value, so it is \
                 not written",
                format!("?ps {} {}", datatype("integer"), none("or")),
            ),
            (
                "nested",
                "a branch's own any_of is an sh:or on its member",
                format!(
                    "?ps <{SH}or> ( [ <{SH}or> ( [ {} ] [ {} ] ) ] [ {} ] )",
                    datatype("integer"),
                    datatype("date"),
                    datatype("boolean"),
                ),
            ),
            (
                "untyped",
                "a branch at a range with no datatype asks nothing, so its union is not written",
                format!("?ps <{SH}maxCount> 1 {}", none("or")),
            ),
        ] {
            assert!(
                ask(
                    &store,
                    &format!(
                        "ASK {{ <{EX}#Parcel> <{SH}property> ?ps . \
                         ?ps <{SH}path> <{EX}#{slot}> . {shape} }}"
                    )
                ),
                "{slot}: {claim}; got:\n{shapes}"
            );
        }
        assert!(
            !ask(
                &store,
                &format!(
                    "ASK {{ {member} ?member . ?member <{SH}minCount>|<{SH}maxCount> ?count }}"
                )
            ),
            "a union's cardinality is the slot's, so no member carries a count; got:\n{shapes}"
        );
        assert!(
            !ask(
                &store,
                "ASK { ?node ?p ?o FILTER(isBlank(?node)) FILTER NOT EXISTS { ?holder ?q ?node } }"
            ),
            "a union that is not written leaves no member behind; got:\n{shapes}"
        );
    }

    #[test]
    fn a_property_read_from_owl_is_not_bounded_to_one_value() {
        use crate::io::Reader;
        let schema = crate::owl_reader::OwlReader::new()
            .read(Path::new("tests/fixtures/reference.ttl"))
            .expect("reference.ttl reads");
        let store = render_to_store(&schema);
        assert!(
            ask(&store, &format!("ASK {{ ?p <{SH}path> ?path }}")),
            "the ontology's properties must get property shapes"
        );
        assert!(
            !ask(&store, &format!("ASK {{ ?p <{SH}maxCount> ?max }}")),
            "an OWL property holds any number of values unless it is functional, which \
             the reader does not record, so no bound may be implied"
        );
    }

    #[test]
    fn required_and_minimum_cardinality_reconcile_to_one_min_count() {
        // `required` and `minimum_cardinality` are two spellings of the same
        // lower bound. Emitting both a `sh:minCount 1` (from `required`) and a
        // `sh:minCount 2` (from the cardinality) yields a self-contradictory
        // shape. They must reconcile to a single count, with the explicit
        // cardinality winning — matching the HTML/effective-cardinality view.
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let mut thing = ClassDefinition::new("Thing");
        thing.class_uri = Some(format!("{EX}#Thing"));
        let mut tags = SlotDefinition::new("tags");
        tags.range = Some("string".to_string());
        tags.required = Some(true);
        tags.minimum_cardinality = Some(2);
        thing.attributes.insert("tags".to_string(), tags);
        // An identifier or key is required whatever its bounds say.
        let mut id = SlotDefinition::new("id");
        id.identifier = true;
        id.minimum_cardinality = Some(0);
        thing.attributes.insert("id".to_string(), id);
        let mut code = SlotDefinition::new("code");
        code.key = true;
        thing.attributes.insert("code".to_string(), code);
        schema.classes.insert("Thing".to_string(), thing);

        let store = render_to_store(&schema);
        for slot in ["id", "code"] {
            assert!(
                ask(
                    &store,
                    &format!("ASK {{ ?p <{SH}path> <{EX}#{slot}> ; <{SH}minCount> 1 }}")
                ),
                "the {slot} slot must carry sh:minCount 1"
            );
        }
        assert!(
            ask(
                &store,
                &format!("ASK {{ ?p <{SH}path> <{EX}#tags> ; <{SH}minCount> 2 }}")
            ),
            "the effective lower bound (2) must be the emitted sh:minCount"
        );
        assert!(
            !ask(
                &store,
                &format!("ASK {{ ?p <{SH}path> <{EX}#tags> ; <{SH}minCount> 1 }}")
            ),
            "the `required`-derived sh:minCount 1 must not coexist with the cardinality's"
        );
    }

    #[test]
    fn a_slot_with_no_lower_bound_emits_no_min_count() {
        // An optional slot (neither `required` nor `minimum_cardinality`) has
        // an effective lower bound of zero, which is the absence of a
        // constraint — it must emit no `sh:minCount` at all, not `sh:minCount 0`.
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let mut thing = ClassDefinition::new("Thing");
        thing.class_uri = Some(format!("{EX}#Thing"));
        let mut note = SlotDefinition::new("note");
        note.range = Some("string".to_string());
        thing.attributes.insert("note".to_string(), note);
        schema.classes.insert("Thing".to_string(), thing);

        let store = render_to_store(&schema);
        assert!(
            !ask(
                &store,
                &format!("ASK {{ ?p <{SH}path> <{EX}#note> ; <{SH}minCount> ?n }}")
            ),
            "a slot with no lower bound must emit no sh:minCount"
        );
    }

    #[test]
    fn a_rule_with_an_empty_condition_side_emits_no_conditional() {
        // A rule whose precondition (or postcondition) carries no
        // slot_conditions has no conditional to express — it must emit no
        // `sh:or` at all, not a degenerate one pointing at an empty shape.
        use crate::linkml::{ClassRule, RuleConditions, SlotCondition};
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let mut c = ClassDefinition::new("Deployment");
        c.class_uri = Some(format!("{EX}#Deployment"));
        let mut region = SlotDefinition::new("region");
        region.range = Some("string".to_string());
        c.attributes.insert("region".to_string(), region);
        c.rules.push(ClassRule {
            title: Some("empty-pre".to_string()),
            description: None,
            preconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: Default::default(), // empty side
            }),
            postconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "region".to_string(),
                    SlotCondition {
                        required: true,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
        });
        schema.classes.insert("Deployment".to_string(), c);

        let store = render_to_store(&schema);
        assert!(
            !ask(&store, &format!("ASK {{ ?s <{SH}or> ?o }}")),
            "an empty-conditioned rule must emit no sh:or"
        );
    }

    #[test]
    fn a_rule_condition_uses_the_slots_own_uri_for_sh_path() {
        // The precondition slot has a distinct `slot_uri`; its property
        // shape's `sh:path` must be that URI (resolved from the *right*
        // slot's definition), not the `{ontology}#{name}` fallback.
        use crate::linkml::{ClassRule, RuleConditions, SlotCondition};
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let mut c = ClassDefinition::new("Deployment");
        c.class_uri = Some(format!("{EX}#Deployment"));
        let mut status = SlotDefinition::new("status");
        status.range = Some("string".to_string());
        status.slot_uri = Some(format!("{EX}#statusProp"));
        c.attributes.insert("status".to_string(), status);
        let mut region = SlotDefinition::new("region");
        region.range = Some("string".to_string());
        c.attributes.insert("region".to_string(), region);
        c.rules.push(ClassRule {
            title: Some("r".to_string()),
            description: None,
            preconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "status".to_string(),
                    SlotCondition {
                        equals_string: Some("actual".to_string()),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
            postconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "region".to_string(),
                    SlotCondition {
                        required: true,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
        });
        schema.classes.insert("Deployment".to_string(), c);

        let store = render_to_store(&schema);
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ {} ?pre <{SH}property> ?p . ?p <{SH}path> <{EX}#statusProp> }}",
                    rule_on("Deployment")
                )
            ),
            "a rule condition must resolve the referenced slot's own slot_uri for sh:path"
        );
    }

    #[test]
    fn equals_number_on_an_integer_range_uses_an_integer_typed_hasvalue() {
        // `sh:hasValue` is RDF term equality (datatype-sensitive). An
        // integer-range slot's instance data is `"N"^^xsd:integer`, so the
        // hasValue literal must be xsd:integer too — a default xsd:double
        // literal could never match, silently inverting the rule. In SPARQL
        // the plain literal `1` is xsd:integer, so this pattern matches only
        // if the stored term is xsd:integer.
        use crate::linkml::{ClassRule, RuleConditions, SlotCondition};
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let mut c = ClassDefinition::new("Task");
        c.class_uri = Some(format!("{EX}#Task"));
        let mut priority = SlotDefinition::new("priority");
        priority.range = Some("integer".to_string());
        c.attributes.insert("priority".to_string(), priority);
        let mut region = SlotDefinition::new("region");
        region.range = Some("string".to_string());
        c.attributes.insert("region".to_string(), region);
        c.rules.push(ClassRule {
            title: Some("p1-needs-region".to_string()),
            description: None,
            preconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "priority".to_string(),
                    SlotCondition {
                        equals_number: Some(1.0),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
            postconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "region".to_string(),
                    SlotCondition {
                        required: true,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
        });
        schema.classes.insert("Task".to_string(), c);

        let store = render_to_store(&schema);
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ {} ?pre <{SH}property> [ <{SH}path> <{EX}#priority> ; \
                     <{SH}hasValue> 1 ] }}",
                    rule_on("Task")
                )
            ),
            "equals_number on an integer range must emit an xsd:integer hasValue"
        );
    }

    #[test]
    fn equals_number_on_a_float_range_uses_a_float_typed_hasvalue() {
        // The A-box types a float-range slot's literals as xsd:float, and
        // `sh:hasValue` is term equality — an xsd:double hasValue could
        // never match conforming data, silently inverting the rule.
        use crate::linkml::{ClassRule, RuleConditions, SlotCondition};
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let mut c = ClassDefinition::new("Task");
        c.class_uri = Some(format!("{EX}#Task"));
        let mut score = SlotDefinition::new("score");
        score.range = Some("float".to_string());
        c.attributes.insert("score".to_string(), score);
        let mut region = SlotDefinition::new("region");
        region.range = Some("string".to_string());
        c.attributes.insert("region".to_string(), region);
        c.rules.push(ClassRule {
            title: Some("scored-needs-region".to_string()),
            description: None,
            preconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "score".to_string(),
                    SlotCondition {
                        equals_number: Some(4.2),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
            postconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "region".to_string(),
                    SlotCondition {
                        required: true,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
        });
        schema.classes.insert("Task".to_string(), c);

        let store = render_to_store(&schema);
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ {} ?pre <{SH}property> [ <{SH}path> <{EX}#score> ; <{SH}hasValue> \
                     \"4.2\"^^<http://www.w3.org/2001/XMLSchema#float> ] }}",
                    rule_on("Task")
                )
            ),
            "equals_number on a float range must emit an xsd:float hasValue, \
             matching the datatype the A-box derives for the same slot"
        );
    }

    #[test]
    fn a_postcondition_equals_number_is_typed_from_its_own_slots_range() {
        // The postcondition slot must resolve to *its own* definition — the
        // resolved range is what types the `equals_number` hasValue. `amount`
        // is integer, `label` is string; a lookup that matched any other slot
        // would type `amount`'s hasValue from `label` (xsd:double) and fail
        // the xsd:integer ASK below.
        use crate::linkml::{ClassRule, RuleConditions, SlotCondition};
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let mut c = ClassDefinition::new("Gate");
        c.class_uri = Some(format!("{EX}#Gate"));
        let mut amount = SlotDefinition::new("amount");
        amount.range = Some("integer".to_string());
        c.attributes.insert("amount".to_string(), amount);
        let mut label = SlotDefinition::new("label");
        label.range = Some("string".to_string());
        c.attributes.insert("label".to_string(), label);
        c.rules.push(ClassRule {
            title: Some("labelled-gates-set-amount".to_string()),
            description: None,
            preconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "label".to_string(),
                    SlotCondition {
                        equals_string: Some("open".to_string()),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
            postconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "amount".to_string(),
                    SlotCondition {
                        equals_number: Some(5.0),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
        });
        schema.classes.insert("Gate".to_string(), c);

        let store = render_to_store(&schema);
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ {} ?post <{SH}property> [ <{SH}path> <{EX}#amount> ; \
                     <{SH}hasValue> 5 ] }}",
                    rule_on("Gate")
                )
            ),
            "postcondition equals_number on an integer slot must emit an xsd:integer hasValue"
        );
    }

    #[test]
    fn a_rule_naming_a_missing_slot_is_skipped_not_emitted_with_a_phantom_iri() {
        // A condition referencing a slot the class doesn't have must NOT
        // emit a shape over a fabricated `{ontology}#{slot}` path (which
        // would reject all valid data). The rule is dropped and reported.
        use crate::linkml::{ClassRule, RuleConditions, SlotCondition};
        use crate::rdf_serializers::shacl_skipped_rules;
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let mut c = ClassDefinition::new("Deployment");
        c.class_uri = Some(format!("{EX}#Deployment"));
        let mut status = SlotDefinition::new("status");
        status.range = Some("string".to_string());
        c.attributes.insert("status".to_string(), status);
        c.rules.push(ClassRule {
            title: Some("ghost-ref".to_string()),
            description: None,
            preconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "status".to_string(),
                    SlotCondition {
                        equals_string: Some("actual".to_string()),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
            postconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "ghost".to_string(),
                    SlotCondition {
                        required: true,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
        });
        schema.classes.insert("Deployment".to_string(), c);

        // No conditional shape emitted (no sh:or), and no phantom `#ghost`
        // path anywhere in the graph.
        let store = render_to_store(&schema);
        assert!(
            !ask(&store, &format!("ASK {{ ?s <{SH}or> ?o }}")),
            "a rule naming a missing slot must emit no conditional shape"
        );
        assert!(
            !ask(&store, &format!("ASK {{ ?p <{SH}path> <{EX}#ghost> }}")),
            "no shape may reference a fabricated property IRI for a missing slot"
        );
        // ...and it's reported, named by its title.
        let skipped = shacl_skipped_rules(&schema);
        assert_eq!(skipped.len(), 1, "got: {skipped:?}");
        assert_eq!(skipped[0].class, "Deployment");
        assert_eq!(skipped[0].rule, "ghost-ref");
    }

    #[test]
    fn a_one_sided_rule_is_skipped_and_reported() {
        use crate::linkml::{ClassRule, RuleConditions, SlotCondition};
        use crate::rdf_serializers::shacl_skipped_rules;
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let mut c = ClassDefinition::new("Deployment");
        c.class_uri = Some(format!("{EX}#Deployment"));
        let mut status = SlotDefinition::new("status");
        status.range = Some("string".to_string());
        c.attributes.insert("status".to_string(), status);
        c.rules.push(ClassRule {
            title: None, // untitled → labeled by index
            description: None,
            preconditions: Some(RuleConditions {
                any_of: Vec::new(),
                slot_conditions: [(
                    "status".to_string(),
                    SlotCondition {
                        equals_string: Some("actual".to_string()),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            }),
            postconditions: None,
        });
        schema.classes.insert("Deployment".to_string(), c);

        let store = render_to_store(&schema);
        assert!(
            !ask(&store, &format!("ASK {{ ?s <{SH}or> ?o }}")),
            "a one-sided rule must emit no conditional shape"
        );
        let skipped = shacl_skipped_rules(&schema);
        assert_eq!(skipped.len(), 1, "got: {skipped:?}");
        assert_eq!(skipped[0].rule, "#1");
    }

    #[test]
    fn a_scalar_slot_projects_to_sh_datatype() {
        let store = render_to_store(&schema_with_constrained_class());
        assert!(
            ask(
                &store,
                &format!(
                    "ASK {{ ?p <{SH}path> <{EX}#code> ; <{SH}datatype> <http://www.w3.org/2001/XMLSchema#string> }}"
                )
            ),
            "a plain scalar slot must carry sh:datatype"
        );
    }

    #[test]
    fn every_shacl_path_has_an_owl_property_declaration() {
        // The SHACL shapes and the OWL ontology must describe the same
        // vocabulary: every `sh:path` in the shapes graph must name a property
        // the OWL output declares. An attribute-style class exercises the case
        // that used to break this — SHACL resolves effective slots, but the
        // OWL writer walked only top-level `slots:`, so a `sh:path` could point
        // at a property the OWL graph never declared.
        use crate::owl_writer::OwlWriter;
        let mut schema = SchemaDefinition::new("test");
        schema.id = Some(EX.to_string());
        let mut order = ClassDefinition::new("Order");
        order.class_uri = Some(format!("{EX}#Order"));
        let mut amount = SlotDefinition::new("amount");
        amount.range = Some("integer".to_string());
        order.attributes.insert("amount".to_string(), amount);
        let mut label = SlotDefinition::new("label");
        label.range = Some("string".to_string());
        order.attributes.insert("label".to_string(), label);
        schema.classes.insert("Order".to_string(), order);

        let dir = TempDir::new().expect("temp dir");
        let owl_path = dir.path().join("ontology.ttl");
        let shapes_path = dir.path().join("shapes.ttl");
        OwlWriter::new()
            .write(&schema, &owl_path)
            .expect("write owl");
        ShaclWriter::new()
            .write(&schema, &shapes_path)
            .expect("write shacl");

        // Both graphs into one store, so a cross-graph query can check that
        // each shape path resolves to an OWL declaration.
        let store = oxigraph::store::Store::new().expect("store");
        for path in [owl_path, shapes_path] {
            let ttl = fs::read_to_string(&path).expect("read ttl");
            store
                .load_from_slice(oxigraph::io::RdfFormat::Turtle, &ttl)
                .unwrap_or_else(|e| panic!("oxigraph rejected TTL: {e}\n\n{ttl}"));
        }

        assert!(
            !ask(
                &store,
                &format!("ASK {{ ?shape <{SH}path> ?p FILTER NOT EXISTS {{ ?p a ?t }} }}")
            ),
            "every sh:path must resolve to a declared OWL property"
        );
    }
}
