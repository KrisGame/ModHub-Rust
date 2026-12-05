use serde_json::{Value, json};

use super::*;
use crate::{
    matching::catalog::CatalogMatching,
    providers::{FileId, Project},
};

fn project(id: Value) -> ProjectId {
    serde_json::from_value(id).unwrap()
}

fn normalize(
    project: &ProjectId,
    version: &VersionId,
    value: Value,
) -> Result<DependencyObservation, SourceError> {
    DependencyObservation::from_provider(project, version, serde_json::from_value(value).unwrap())
}

#[test]
fn modrinth_keeps_version_only_targets_and_unknown_relation_vocabulary() {
    let from = project(json!({"source": "modrinth", "id": "From"}));
    let version = VersionId(from.0.clone());
    let target = VersionId(project(json!({"source": "modrinth", "id": "Target"})).0);
    for (wire_kind, expected) in [
        (json!("required"), RelationKind::Required),
        (json!("optional"), RelationKind::Optional),
        (json!("embedded"), RelationKind::Embedded),
        (json!("incompatible"), RelationKind::Incompatible),
        (
            json!({"other": "future"}),
            RelationKind::Unknown("future".into()),
        ),
    ] {
        let edge = normalize(
            &from,
            &version,
            json!({
                "origin": version,
                "target_version": target,
                "filename": "fixture.jar",
                "kind": wire_kind,
                "provenance": {"api_version": "v2", "fetched_at_unix_ms": 42, "source_metadata": {}}
            }),
        )
        .unwrap();
        assert_eq!(edge.kind, expected);
        assert_eq!(
            edge.origin.artifact,
            Some(Artifact::Version(version.clone()))
        );
        assert_eq!(
            edge.target.artifact,
            Some(Artifact::Version(target.clone()))
        );
        assert_eq!(edge.target.project_identity(None), None);
        assert_eq!(edge.target.filename.as_deref(), Some("fixture.jar"));
        assert_eq!(edge.evidence_status, EvidenceStatus::Declared);
        assert_eq!(edge.evidence_source, EvidenceSource::OfficialApi);
        assert_eq!(edge.provenance.fetched_at_unix_ms, Some(42));
        assert_eq!(edge.context, RelationContext::default());
    }
}

#[test]
fn curseforge_and_local_declarations_keep_file_scope_and_raw_evidence() {
    for (id, file_label, expected, metadata) in [
        (
            json!({"source": "curseforge", "id": 17}),
            "17",
            EvidenceSource::FileMetadata,
            json!({"relationType": 1}),
        ),
        (
            json!({"source": "local", "id": "sha256:example"}),
            "sha256:example",
            EvidenceSource::LocalDescriptor,
            json!({"declared_id": "unresolved", "descriptor": "fabric.mod.json"}),
        ),
    ] {
        let from = project(id);
        let version = VersionId(from.0.clone());
        let file = FileId {
            version: version.clone(),
            external_file: file_label.to_owned().try_into().unwrap(),
        };
        let target = (expected == EvidenceSource::FileMetadata)
            .then(|| project(json!({"source": "curseforge", "id": 18})));
        let edge = normalize(
            &from,
            &version,
            json!({
                "origin": version,
                "origin_file": file,
                "kind": "embedded",
                "target_project": target,
                "constraint": "1.20.x || >=1.21",
                "provenance": {"source_metadata": metadata}
            }),
        )
        .unwrap();
        assert_eq!(edge.origin.artifact, Some(Artifact::File(file)));
        assert_eq!(edge.kind, RelationKind::Embedded);
        assert_eq!(edge.evidence_source, expected);
        assert_eq!(
            edge.context.version_constraint.as_deref(),
            Some("1.20.x || >=1.21")
        );
        assert_eq!(
            edge.target.project_identity(None),
            target.map(ProjectIdentity::Source)
        );
        assert_eq!(edge.target.artifact, None);
        assert_eq!(
            edge.target.declared_mod_id.as_deref(),
            metadata["declared_id"].as_str()
        );
        assert_eq!(
            serde_json::to_value(edge.provenance.source_metadata).unwrap(),
            metadata
        );
    }
}

#[test]
fn rejects_mismatched_origins_and_provider_namespaces() {
    let from = project(json!({"source": "modrinth", "id": "17"}));
    let version = VersionId(from.0.clone());
    for (field, invalid) in [
        ("origin", json!({"source": "modrinth", "id": "different"})),
        (
            "origin_file",
            json!({"version": {"source": "modrinth", "id": "different"}, "external_file": "mod.jar"}),
        ),
        ("target_project", json!({"source": "curseforge", "id": 17})),
        ("target_version", json!({"source": "local", "id": "17"})),
    ] {
        let mut declaration = json!({
            "origin": version,
            "kind": "required",
            "provenance": {"source_metadata": {}}
        });
        declaration[field] = invalid;
        assert_eq!(
            normalize(&from, &version, declaration),
            Err(SourceError::InvalidResponse)
        );
    }
}

#[test]
fn reverse_view_preserves_project_observation_and_inferred_status() {
    let origin = project(json!({"source": "modrinth", "id": "Addon"}));
    let target = project(json!({"source": "curseforge", "id": 42}));
    let edge = DependencyObservation {
        origin: RelationOrigin {
            project: origin,
            artifact: None,
        },
        target: RelationTarget {
            project: Some(target),
            ..RelationTarget::default()
        },
        kind: RelationKind::Addon,
        context: RelationContext::default(),
        evidence_source: EvidenceSource::ProjectDescription,
        evidence_status: EvidenceStatus::Inferred,
        provenance: serde_json::from_value(json!({"source_metadata": {}})).unwrap(),
    };
    for direction in [Direction::Forward, Direction::Reverse] {
        let view = RelationView {
            observation: &edge,
            direction,
        };
        assert!(std::ptr::eq(view.observation, &edge));
        assert_eq!(view.observation.kind, RelationKind::Addon);
        assert_eq!(view.observation.evidence_status, EvidenceStatus::Inferred);
    }
}

#[test]
fn canonical_projection_requires_matching_membership_and_keeps_source_artifacts() {
    let listing = |id, provenance| -> Project {
        serde_json::from_value(json!({"id": id, "title": "Fixture", "slug": "fixture",
            "kinds": ["mod"], "provenance": provenance}))
        .unwrap()
    };
    let mr = listing(
        json!({"source": "modrinth", "id": "Fixture"}),
        json!({
            "fetched_at_unix_ms": 100,
            "source_metadata": {"wiki_url": "https://curseforge.com/minecraft/mc-mods/fixture"}
        }),
    );
    let cf = listing(
        json!({"source": "curseforge", "id": 42}),
        json!({
            "fetched_at_unix_ms": 100,
            "official_url": "https://curseforge.com/minecraft/mc-mods/fixture",
            "source_metadata": {"wikiUrl": "https://modrinth.com/mod/fixture"}
        }),
    );
    let mut matching = CatalogMatching::new(100);
    let target = |listing: &Project| RelationTarget {
        project: Some(listing.id.clone()),
        artifact: Some(Artifact::Version(VersionId(listing.id.0.clone()))),
        ..RelationTarget::default()
    };
    let left = target(&mr);
    let right = target(&cf);
    assert!(matching.observe(std::slice::from_ref(&mr)).is_empty());
    assert_ne!(left.project_identity(None), right.project_identity(None));
    let groups = matching.observe(std::slice::from_ref(&cf));
    assert!(matches!(
        left.project_identity(groups.first()),
        Some(ProjectIdentity::Canonical(_))
    ));
    assert_eq!(
        left.project_identity(groups.first()),
        right.project_identity(groups.first())
    );
    assert_ne!(left.artifact, right.artifact);
}
