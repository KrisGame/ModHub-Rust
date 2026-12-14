//! File-scoped evidence from verified descriptors. Provider project IDs and
//! distribution version labels are never treated as loader mod IDs or versions.
use super::*;
use crate::providers::{DependencyKind, local::LocalFileInspection};
use serde_json::Value;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Evidence {
    pub sha256: String,
    pub descriptor: String,
    pub modules: BTreeMap<String, String>,
    rules: Vec<Rule>,
}
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
struct Rule {
    origin: String,
    target: String,
    kind: DependencyKind,
    constraint: Constraint,
}

type Modules<'a> = BTreeMap<&'a str, std::collections::BTreeSet<&'a str>>;
pub(super) fn provided<'a>(graph: &DependencyGraph, inputs: &'a Inputs<'_>) -> Modules<'a> {
    let mut modules = Modules::new();
    for node in &graph.nodes {
        for evidence in inputs
            .metadata
            .get(&Subject::File(node.file.clone()))
            .into_iter()
            .flatten()
            .filter_map(|r| r.artifact.as_ref())
        {
            for (id, version) in &evidence.modules {
                modules.entry(id).or_default().insert(version);
            }
        }
    }
    modules
}
impl Evidence {
    fn provide(&mut self, id: &str, version: &str) -> Option<()> {
        if !valid_id(id)
            || self.modules.len() >= 256
            || self.modules.insert(id.into(), version.into()).is_some()
        {
            return None;
        }
        Some(())
    }
    pub(super) fn check(&self, provided: &Modules<'_>, report: &mut Assessment) {
        for rule in &self.rules {
            let expected = || {
                vec![format!(
                    "{} {:?} {} {}",
                    rule.origin, rule.kind, rule.target, rule.constraint.expression
                )]
            };
            let Some(found) = provided.get(rule.target.as_str()) else {
                if rule.kind == DependencyKind::Required {
                    report.add(Field::ModIds, Code::MissingMetadata, expected(), None)
                }
                continue;
            };
            for version in found {
                let code = match (
                    rule.kind == DependencyKind::Incompatible,
                    versions::evaluate(
                        rule.constraint.syntax,
                        &rule.constraint.expression,
                        Some(version),
                    ),
                ) {
                    (true, Verdict::Mismatch) | (false, Verdict::Match) => continue,
                    (_, Verdict::MissingVersion | Verdict::Unsupported) => Code::Unsupported,
                    _ if found.len() > 1 => Code::ConflictingMetadata,
                    _ => Code::Mismatch,
                };
                report.add(Field::ModIds, code, expected(), Some((*version).into()));
                break;
            }
        }
        report.reasons.sort();
        report.reasons.dedup();
    }
}

fn valid_id(id: &str) -> bool {
    (2..=64).contains(&id.len())
        && id.as_bytes()[0].is_ascii_lowercase()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn sides(value: Option<&Value>, server: &str) -> Option<Vec<Side>> {
    match value.map_or(Some("*"), Value::as_str)? {
        "*" => Some(vec![Side::Client, Side::Server]),
        "client" => Some(vec![Side::Client]),
        s if s == server => Some(vec![Side::Server]),
        _ => None,
    }
}

/// Only the active loader and an enabled parent may contribute children.
pub fn nested_jars<'a>(
    item: &'a LocalFileInspection,
    loader: &Loader,
    side: Side,
) -> Option<&'a Value> {
    let raw = item
        .project
        .as_ref()?
        .provenance
        .source_metadata
        .get("descriptors")?;
    let (active, list) = match loader {
        Loader::Fabric => (
            sides(raw.pointer("/fabric.mod.json/environment"), "server")?,
            raw.pointer("/fabric.mod.json/jars"),
        ),
        Loader::Quilt => (
            sides(
                raw.pointer("/quilt.mod.json/minecraft/environment"),
                "dedicated_server",
            )?,
            raw.pointer("/quilt.mod.json/quilt_loader/jars"),
        ),
        _ => return None,
    };
    list.filter(|_| active.contains(&side))
}

/// Unsupported schemas, conditional requirements and malformed declarations
/// provide no positive compatibility evidence.
pub fn from_inspections(
    items: &[LocalFileInspection],
    loader: &Loader,
    side: Side,
) -> Option<Metadata> {
    let (path, syntax, loader_id) = match loader {
        Loader::Fabric => ("fabric.mod.json", Syntax::Fabric, "fabricloader"),
        Loader::Quilt => ("quilt.mod.json", Syntax::Quilt, "quilt_loader"),
        Loader::Forge => ("META-INF/mods.toml", Syntax::Maven, "forge"),
        Loader::NeoForge => ("META-INF/neoforge.mods.toml", Syntax::Maven, "neoforge"),
        _ => return None,
    };
    let mut meta = Metadata {
        loaders: Some(vec![loader.clone()]),
        kind: Some(ContentKind::Mod),
        ..Default::default()
    };
    let mut evidence = Evidence {
        sha256: items.first()?.sha256.clone(),
        descriptor: path.into(),
        modules: BTreeMap::new(),
        rules: vec![],
    };
    let (mut game, mut loaders, mut java) = (Vec::new(), Vec::new(), Vec::new());
    for (i, item) in items.iter().enumerate() {
        let raw = item
            .project
            .as_ref()?
            .provenance
            .source_metadata
            .get("descriptors")?
            .get(path)?;
        let (body, active) = match loader {
            Loader::Fabric => {
                if raw["schemaVersion"].as_u64() != Some(1)
                    || ["depends", "breaks"]
                        .iter()
                        .any(|k| raw.get(k).is_some_and(|v| !v.is_object()))
                {
                    return None;
                }
                (raw, Some(sides(raw.get("environment"), "server")?))
            }
            Loader::Quilt => {
                let body = raw.get("quilt_loader")?;
                if raw["schema_version"].as_u64() != Some(1)
                    || body["group"].as_str()?.is_empty()
                    || raw.get("minecraft").is_some_and(|v| !v.is_object())
                {
                    return None;
                }
                (
                    body,
                    Some(sides(
                        raw.pointer("/minecraft/environment"),
                        "dedicated_server",
                    )?),
                )
            }
            Loader::Forge | Loader::NeoForge => {
                // FML loaderVersion is not a Forge release. Dependency.side
                // scopes a dependency, it cannot establish the mod's side.
                raw["modLoader"].as_str()?;
                if *loader == Loader::Forge {
                    raw["loaderVersion"].as_str()?;
                }
                let [entry] = raw["mods"].as_array()?.as_slice() else {
                    return None;
                };
                (entry, None)
            }
            _ => return None,
        };
        if i == 0 {
            meta.sides = active;
        } else if !active?.contains(&side) {
            continue;
        }
        let id = body[if syntax == Syntax::Maven {
            "modId"
        } else {
            "id"
        }]
        .as_str()?;
        let version = body["version"]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 128 && !v.chars().any(char::is_control))?;
        evidence.provide(id, version)?;
        if let Some(aliases) = body.get("provides") {
            for alias in aliases.as_array()? {
                evidence.provide(alias.as_str()?, version)?;
            }
        }
        if i == 0 {
            meta.mod_ids = Some(evidence.modules.keys().cloned().collect());
        }
        for dep in &item.dependencies {
            let fields = &dep.provenance.source_metadata;
            if fields.get("descriptor")?.as_str()? != path {
                continue;
            }
            let declaration = fields.get("declaration")?;
            match &dep.kind {
                DependencyKind::Other(k)
                    if syntax == Syntax::Fabric
                        && matches!(k.as_str(), "recommended" | "conflicts") =>
                {
                    continue;
                }
                DependencyKind::Optional if syntax == Syntax::Fabric => continue,
                DependencyKind::Other(_) | DependencyKind::Embedded => return None,
                _ => {}
            }
            if syntax == Syntax::Maven {
                match declaration
                    .get("side")
                    .map_or(Some("BOTH"), Value::as_str)?
                {
                    "CLIENT" if side == Side::Server => continue,
                    "SERVER" if side == Side::Client => continue,
                    "BOTH" | "CLIENT" | "SERVER" => {}
                    _ => return None,
                }
                if *loader == Loader::Forge {
                    declaration["mandatory"].as_bool()?;
                }
            }
            if syntax == Syntax::Quilt
                && declaration.get("optional").is_some_and(|v| !v.is_boolean())
            {
                return None;
            }
            let target = fields.get("declared_id")?.as_str()?;
            if !valid_id(target) {
                return None;
            }
            let expression = dep.constraint.as_deref().unwrap_or("*");
            if expression.len() > 1024
                || (syntax == Syntax::Fabric
                    && !(declaration.is_string()
                        || declaration
                            .as_array()
                            .is_some_and(|a| !a.is_empty() && a.iter().all(Value::is_string))))
            {
                return None;
            }
            let constraint = Constraint {
                syntax,
                expression: expression.into(),
            };
            let runtime = match target {
                "minecraft" => &mut game,
                "java" => &mut java,
                t if t == loader_id => &mut loaders,
                _ => {
                    if evidence.rules.len() >= 512 {
                        return None;
                    }
                    evidence.rules.push(Rule {
                        origin: id.into(),
                        target: target.into(),
                        kind: dep.kind.clone(),
                        constraint,
                    });
                    continue;
                }
            };
            if dep.kind == DependencyKind::Incompatible {
                return None;
            }
            if !runtime.contains(&constraint) {
                runtime.push(constraint);
            }
        }
    }
    if !game.is_empty() {
        meta.game_constraints = Some(game);
    }
    if syntax != Syntax::Maven {
        meta.loader_versions = Some(loaders);
        meta.java_versions = Some(java);
    } else {
        if !loaders.is_empty() {
            meta.loader_versions = Some(loaders);
        }
        if !java.is_empty() {
            meta.java_versions = Some(java);
        }
    }
    meta.artifact = Some(evidence);
    Some(meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        dependencies::ProjectIdentity,
        dependencies::graph::Node,
        providers::{SourceId, VersionId},
    };
    #[test]
    fn preflight_required_and_incompatible_use_selected_internal_versions() {
        let source = SourceId::Modrinth("example".to_string().try_into().unwrap());
        let project = ProjectId(source.clone());
        let version = VersionId(source);
        let file = FileId {
            version: version.clone(),
            external_file: "file.jar".to_string().try_into().unwrap(),
        };
        let node = Node {
            identity: ProjectIdentity::Source(project.clone()),
            project,
            version,
            version_number: Some("99".into()),
            file: file.clone(),
            filename: "file.jar".into(),
            depth: 0,
            parent: None,
        };
        let graph = DependencyGraph {
            nodes: vec![node],
            roots: vec![0],
            ..Default::default()
        };
        let env = Environment {
            game_version: GameVersion("1.21".to_string().try_into().unwrap()),
            loader: Loader::Fabric,
            side: Some(Side::Client),
            java_version: None,
            loader_version: None,
        };
        let check = |kind, version: Option<&str>| {
            let evidence = Evidence {
                sha256: "f".repeat(64),
                descriptor: "fabric.mod.json".into(),
                modules: version
                    .into_iter()
                    .map(|v| ("api".into(), v.into()))
                    .collect(),
                rules: vec![Rule {
                    origin: "example".into(),
                    target: "api".into(),
                    kind,
                    constraint: Constraint {
                        syntax: Syntax::Fabric,
                        expression: ">=3.4.0".into(),
                    },
                }],
            };
            let meta = Metadata {
                artifact: Some(evidence),
                kind: Some(ContentKind::Mod),
                game_versions: Some(vec![env.game_version.clone()]),
                loaders: Some(vec![Loader::Fabric]),
                loader_versions: Some(vec![]),
                java_versions: Some(vec![]),
                mod_ids: Some(vec!["example".into()]),
                sides: Some(vec![Side::Client]),
                ..Default::default()
            };
            let inputs = Inputs {
                metadata: BTreeMap::from([(Subject::File(file.clone()), vec![meta])]),
                ..Default::default()
            };
            assess_graph(&graph, &env, &inputs).state
        };
        assert_eq!(check(DependencyKind::Required, None), State::Unknown);
        assert_eq!(
            check(DependencyKind::Required, Some("3.3")),
            State::Incompatible
        );
        assert_eq!(
            check(DependencyKind::Required, Some("3.4.1+build")),
            State::CompatibleMetadata
        );
        assert_eq!(
            check(DependencyKind::Incompatible, Some("3.4.1")),
            State::Incompatible
        );
        assert_eq!(
            check(DependencyKind::Optional, None),
            State::CompatibleMetadata
        );
    }
}
