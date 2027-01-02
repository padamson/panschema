//! The shipped agent-facing skill is held true by these tests rather than by
//! discipline.
//!
//! Two mechanisms, with deliberately different reach. The manifest and
//! operations examples are **extracted from the reference file and executed**,
//! so a documented example that stops working fails here. And each of the code's own enumerations —
//! output formats, CLI subcommands, `[generate]` keys — asserts that the
//! reference mentions every entry, so a new capability cannot ship
//! undocumented. Neither checks that the surrounding prose is *accurate*; that
//! residue is stated in the skill itself.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn skill_md() -> String {
    fs::read_to_string(repo_root().join("skills/panschema-usage/SKILL.md")).expect("SKILL.md")
}

/// The skill directory's name. The frontmatter must repeat it, so the two
/// are compared rather than both hard-coded.
const SKILL_DIR: &str = "panschema-usage";

/// SKILL.md's YAML frontmatter, parsed. Any spelling the skill format
/// accepts — a flow mapping, a quoted or bare value — has to pass.
fn skill_frontmatter() -> serde_norway::Value {
    let skill = skill_md();
    let frontmatter = skill
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map(|(front, _)| front.to_string())
        .expect("SKILL.md opens with frontmatter");
    serde_norway::from_str(&frontmatter).expect("SKILL.md frontmatter is YAML")
}

fn skill_ref(name: &str) -> String {
    let path = repo_root()
        .join("skills/panschema-usage/references")
        .join(name);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The first block in `markdown` fenced as `language`.
fn first_block(markdown: &str, language: &str) -> String {
    let fence = format!("```{language}");
    let start = markdown
        .find(&fence)
        .unwrap_or_else(|| panic!("the reference must carry a fenced {language} example"));
    let after = &markdown[start + fence.len()..];
    let end = after.find("```").expect("unterminated fence");
    after[..end].trim_start_matches('\n').to_string()
}

/// The manifest reference's example, run for real: build a package around it,
/// invoke `generate`, and require the artifacts it promises.
#[test]
fn the_documented_manifest_example_actually_generates() {
    let example = first_block(&skill_ref("manifest.md"), "toml");
    assert!(
        example.contains("[schemas.") && example.contains("[generate."),
        "the example must show both tables — a lone [generate] block is the \
         documented no-op trap; got:\n{example}"
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    fs::create_dir_all(root.join("schema")).expect("schema dir");
    fs::write(
        root.join("panschema-publish.toml"),
        "[schema]\nname = \"demo\"\nversion = \"0.1.0\"\nlinkml = \"1.7.0\"\n\n\
         [files]\nmain = \"schema/demo.yaml\"\n",
    )
    .expect("publish toml");
    fs::write(
        root.join("schema/demo.yaml"),
        "id: https://example.org/demo\nname: demo\ndefault_range: string\n\
         classes:\n  Thing:\n    attributes:\n      id: {identifier: true}\n",
    )
    .expect("schema");
    fs::write(root.join("panschema.toml"), &example).expect("manifest");

    let out = Command::new(env!("CARGO_BIN_EXE_panschema"))
        .arg("generate")
        .current_dir(root)
        .output()
        .expect("run generate");
    assert!(
        out.status.success(),
        "the documented manifest example must generate cleanly.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Every output path the example declares must exist afterwards.
    let declared: Vec<&str> = example
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(_, v)| v.trim().trim_matches('"'))
        .filter(|v| v.contains('/') && !v.starts_with('.'))
        .collect();
    assert!(
        !declared.is_empty(),
        "the example should declare at least one output path"
    );
    for rel in declared {
        assert!(
            root.join(rel).exists(),
            "example declares `{rel}` but generation produced no such file; \
             stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// The operations example, run for real: generate from its schema and manifest,
/// and compare the document's paths with the table beneath them.
#[test]
fn the_documented_operations_example_has_the_paths_it_lists() {
    let reference = skill_ref("manifest.md");
    let (_, section) = reference
        .split_once("### `[generate.<name>.operations]`")
        .expect("the operations section");
    let (_, table) = section
        .split_once("| Path | Methods |")
        .expect("the table of the example's paths");
    let documented: BTreeMap<String, BTreeSet<String>> = table
        .lines()
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .map(|row| {
            let mut names = row.split('`').skip(1).step_by(2).map(str::to_string);
            let path = names.next().expect("a path in each row");
            (path, names.map(|method| method.to_lowercase()).collect())
        })
        .collect();

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    fs::write(
        root.join("panschema-publish.toml"),
        "[schema]\nname = \"depot\"\nversion = \"0.1.0\"\nlinkml = \"1.7.0\"\n\n\
         [files]\nmain = \"depot.yaml\"\n",
    )
    .expect("publish toml");
    fs::write(
        root.join("depot.yaml"),
        format!(
            "id: https://example.org/depot\nname: depot\ndefault_range: string\n{}",
            first_block(section, "yaml")
        ),
    )
    .expect("schema");
    fs::write(
        root.join("panschema.toml"),
        format!(
            "[schemas.depot]\npath = \".\"\n\n{}",
            first_block(section, "toml")
        ),
    )
    .expect("manifest");

    let out = Command::new(env!("CARGO_BIN_EXE_panschema"))
        .arg("generate")
        .current_dir(root)
        .output()
        .expect("run generate");
    assert!(
        out.status.success(),
        "the documented operations example must generate.\nstderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let document = fs::read_to_string(root.join("api/openapi.json")).expect("the document");
    let document: serde_json::Value = serde_json::from_str(&document).expect("JSON");
    let generated: BTreeMap<String, BTreeSet<String>> = document["paths"]
        .as_object()
        .expect("paths")
        .iter()
        .map(|(path, item)| {
            let methods = item.as_object().expect("a path item").keys();
            let methods = methods.filter(|key| *key != "parameters").cloned();
            (path.clone(), methods.collect())
        })
        .collect();
    assert_eq!(documented, generated);
}

#[test]
fn every_output_format_is_documented() {
    let doc = skill_ref("formats.md");
    for id in panschema::io::FormatRegistry::with_defaults().writer_format_ids() {
        assert!(
            doc.contains(id),
            "format `{id}` is registered but absent from the formats reference"
        );
    }
}

#[test]
fn every_finding_kind_is_documented() {
    let doc = skill_ref("cli.md");
    for kind in panschema::findings::kind::ALL {
        assert!(
            doc.contains(&format!("`{kind}`")),
            "finding kind `{kind}` can be reported but is absent from the CLI reference"
        );
    }
}

#[test]
fn the_refused_schema_defects_row_lists_exactly_the_kinds_strict_refuses() {
    let doc = skill_ref("cli.md");
    let row = doc
        .lines()
        .find(|line| line.starts_with("| A schema defect bare `verify --strict` refuses |"))
        .expect("the CLI reference has a row of the schema defects --strict refuses");
    let listed: std::collections::BTreeSet<&str> = row
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|token| token.contains('/'))
        .collect();
    let refused: std::collections::BTreeSet<&str> = panschema::findings::kind::ALL
        .iter()
        .copied()
        .filter(|kind| panschema::diagnostics::refused_under_strict(kind))
        .collect();
    assert_eq!(
        listed, refused,
        "the row says which schema load warnings fail bare `verify --strict`"
    );
}

#[test]
fn every_generate_manifest_key_is_documented() {
    let doc = skill_ref("manifest.md");
    // The serialized field names are the source of truth for what a manifest
    // may contain; a renamed or added key must reach the reference.
    // Matched as a documented key — the name in backticks — not as a
    // substring: `datasets` shipped undocumented while the word appeared in
    // another table's prose, which a bare `contains` read as covered.
    let documents = |key: &str| doc.contains(&format!("`{key}`"));
    for key in panschema::manifest::GenerateConfig::key_names() {
        assert!(
            documents(&key),
            "`[generate]` key `{key}` is accepted by the parser but absent \
             from the manifest reference"
        );
    }
    for key in panschema::manifest::CheckConfig::key_names() {
        assert!(
            documents(&key),
            "`[check]` key `{key}` is accepted by the parser but absent \
             from the manifest reference"
        );
    }
    for annotation in panschema::diagnostics::SLOT_SEMANTICS_FAMILIES
        .iter()
        .map(|family| family.annotation)
    {
        assert!(
            doc.contains(annotation),
            "schema-declared semantic `{annotation}` is read by the loader but absent \
             from the manifest reference"
        );
    }
    let value_claims = doc
        .lines()
        .find(|line| line.contains("`asserts_value`"))
        .expect("the manifest reference has a row for `asserts_value`");
    for field in panschema::diagnostics::VALUE_CLAIM_FIELDS {
        assert!(
            value_claims.contains(&format!("{field}: <slot>")),
            "`asserts_value` takes `{field}`, which its row in the manifest reference does \
             not show in the value's shape"
        );
    }
    for verdict in ["A claim fails", "reported uncheckable", "never as holding"] {
        assert!(
            value_claims.contains(verdict),
            "the `asserts_value` row no longer states the verdict `{verdict}`"
        );
    }
    let empty_claims = doc
        .lines()
        .find(|line| line.starts_with("| *(empty claims)* |"))
        .expect("the manifest reference has a row for `asserts_empty`");
    for field in panschema::diagnostics::EMPTY_CLAIM_FIELDS {
        assert!(
            empty_claims.contains(&format!("{field}: <slot>")),
            "`asserts_empty` takes `{field}`, which its row in the manifest reference does \
             not show in the value's shape"
        );
    }
}

/// The CLI reference and the binary agree on the subcommand roster in both
/// directions. `styleguide` is compiled only under the `dev` feature, so it
/// may be documented without being in this build's `--help`.
#[test]
fn every_subcommand_is_documented() {
    let help = Command::new(env!("CARGO_BIN_EXE_panschema"))
        .arg("--help")
        .output()
        .expect("run panschema --help");
    let help = String::from_utf8_lossy(&help.stdout);
    let commands = help
        .split("Commands:")
        .nth(1)
        .expect("a Commands: block")
        .lines()
        .skip(1)
        .take_while(|l| !l.trim().is_empty())
        .filter_map(|l| l.split_whitespace().next())
        .filter(|name| *name != "help")
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert!(
        commands.contains(&"verify".to_string()),
        "help lists verify: {help}"
    );

    let doc = skill_ref("cli.md");
    for sub in &commands {
        assert!(
            doc.contains(&format!("| `{sub}`")) || doc.contains(&format!("| `{sub} ")),
            "subcommand `{sub}` is absent from the CLI reference's table"
        );
    }
    let documented = doc
        .lines()
        .filter_map(|l| l.strip_prefix("| `"))
        .filter_map(|l| l.split('`').next())
        .map(|name| name.split_whitespace().next().unwrap_or(name).to_string())
        .collect::<Vec<_>>();
    for name in &documented {
        assert!(
            commands.contains(name) || name == "styleguide",
            "the CLI reference documents `{name}`, which this binary does not have"
        );
    }
    assert!(
        doc.contains("| `fetch --check` |"),
        "the lockfile check is `fetch --check`; the CLI reference must carry its row"
    );
    assert!(
        doc.contains("| `verify` |"),
        "`verify` is the conformance command; the CLI reference must carry its row"
    );

    // A retired name anywhere in the shipped docs would send an agent to a
    // command the binary rejects. Release history keeps its own words.
    let root = repo_root();
    let mut stale = Vec::new();
    let mut stack = vec![root.join("docs"), root.join("skills")];
    let mut files: Vec<PathBuf> = ["README.md", "WHY.md", "AGENTS.md", "CLAUDE.md"]
        .iter()
        .map(|f| root.join(f))
        .collect();
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "md") {
                files.push(path);
            }
        }
    }
    for path in files {
        let text = fs::read_to_string(&path).expect("read doc");
        if text.contains("panschema validate") {
            stale.push(
                path.strip_prefix(&root)
                    .unwrap_or(&path)
                    .display()
                    .to_string(),
            );
        }
    }
    assert!(
        stale.is_empty(),
        "these docs still name the retired `panschema validate`: {stale:?}"
    );
}

/// The skill's own entry point must point at each reference, or the depth is
/// unreachable in a session that only loads SKILL.md.
#[test]
fn the_skill_links_every_reference() {
    let skill = skill_md();
    for name in ["cli.md", "manifest.md", "formats.md"] {
        assert!(skill.contains(name), "SKILL.md must link references/{name}");
    }
    let refs = repo_root().join("skills/panschema-usage/references");
    for entry in fs::read_dir(&refs).expect("references dir") {
        let file = entry.expect("dir entry").file_name();
        let name = file.to_string_lossy();
        assert!(
            skill.contains(name.as_ref()),
            "references/{name} exists but SKILL.md never links it"
        );
    }
    let _ = Path::new("");
}

/// The skill reaches consumers through the Agent Skills CLI, which copies it
/// and compares nothing: the frontmatter's `metadata.version` is the only
/// version an installed copy carries. It must be present, and written in the
/// one shape the version guard reads — a double-quoted string on the
/// `version:` line under `metadata:`. YAML would accept a bare `1.0` as a
/// float and single quotes as a string; the guard reads both as nothing, so
/// requiring the literal shape here keeps the two from disagreeing about one
/// file.
///
/// The skill versions on its own cadence rather than the crate's: the crate
/// version on the default branch is the last release, while the skill there
/// describes the next one, so pinning them made the skill claim a release
/// whose binary it did not match.
///
/// The license travels in the frontmatter too, and it is the crate's: the
/// skill is distributed on its own, so that field is the only license a
/// consumer of it sees.
#[test]
fn the_skill_declares_a_quoted_version_and_the_crate_license() {
    let front = skill_frontmatter();
    let version = front
        .get("metadata")
        .and_then(|m| m.get("version"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .expect("SKILL.md declares metadata.version as a string");
    assert!(
        skill_md().contains(&format!("\n  version: \"{version}\"\n")),
        "metadata.version must be the double-quoted string the version guard reads: \
         `  version: \"{version}\"`"
    );

    assert_eq!(
        front.get("license").and_then(|l| l.as_str()),
        Some(env!("CARGO_PKG_LICENSE")),
        "the skill's frontmatter license must be the crate's"
    );
}

/// The two published crates carry one version, the tool crate's dependency
/// on the model crate names that same version (so `cargo publish` resolves
/// the release built beside it, not an older one), and the viz crate is
/// never published. Read from `cargo metadata`, so any spelling of the
/// manifests that cargo accepts passes.
#[test]
fn published_crates_share_the_workspace_version_and_viz_is_not_published() {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(repo_root())
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("cargo metadata is JSON");
    let packages = metadata["packages"].as_array().expect("packages");
    let package = |name: &str| {
        packages
            .iter()
            .find(|p| p["name"] == name)
            .unwrap_or_else(|| panic!("{name} is a workspace member"))
    };
    let tool = package("panschema");
    let model = package("panschema-model");
    let viz = package("panschema-viz");

    assert_eq!(
        tool["version"], model["version"],
        "the published crates version in lockstep"
    );
    let requirement = tool["dependencies"]
        .as_array()
        .expect("dependencies")
        .iter()
        .find(|d| d["name"] == "panschema-model")
        .expect("panschema depends on panschema-model")["req"]
        .as_str()
        .expect("a version requirement");
    assert_eq!(
        requirement.trim_start_matches('^'),
        model["version"].as_str().expect("version"),
        "the dependency requirement is the workspace version"
    );
    assert_eq!(
        viz["publish"],
        serde_json::json!([]),
        "panschema-viz is never published"
    );
}

/// The skill has to live where the Agent Skills CLI finds it, under a
/// directory its own frontmatter names. A copy left under `.claude/skills/`
/// would be project-local (visible only when working *in* panschema) and
/// would drift from the distributed one — including a copy under the
/// pre-rename name, which would shadow-load while documenting a CLI that no
/// longer exists.
#[test]
fn the_skill_ships_from_the_skills_directory_only() {
    assert!(
        repo_root()
            .join(format!("skills/{SKILL_DIR}/SKILL.md"))
            .is_file(),
        "the skills directory holds the skill"
    );
    assert_eq!(
        skill_frontmatter().get("name").and_then(|n| n.as_str()),
        Some(SKILL_DIR),
        "the frontmatter must name the directory it sits in — the install \
         keys on the pair agreeing"
    );
    for name in [SKILL_DIR, "panschema"] {
        assert!(
            !repo_root().join(".claude/skills").join(name).exists(),
            "no project-local `{name}` shadows the shipped skill"
        );
    }
}
