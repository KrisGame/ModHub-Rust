use super::*;
use modhub::dependencies::compatibility::{Code, Field, State, assess};
use std::io::Write;
use zip::{ZipWriter, write::SimpleFileOptions};
fn jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in entries {
        zip.start_file(
            *name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
fn env() -> Environment {
    Environment {
        loader: Loader::Fabric,
        side: Some(Side::Client),
        game_version: GameVersion("1.21.1".to_string().try_into().unwrap()),
        loader_version: Some("0.16.14".into()),
        java_version: None,
    }
}
fn read(bytes: &[u8]) -> LocalFileInspection {
    LocalProvider::inspect_import("checked.jar", bytes, &CancellationToken::new()).unwrap()
}
fn scan(bytes: &[u8]) -> Result<Vec<LocalFileInspection>, AppError> {
    ArchiveScan::read(read(bytes), bytes, &CancellationToken::new(), &env())
}
fn fabric(raw: &[u8]) -> Option<CompatMetadata> {
    artifact::from_inspections(
        &scan(&jar(&[("fabric.mod.json", raw)])).unwrap(),
        &Loader::Fabric,
        Side::Client,
    )
}
const SIMPLE:&[u8]=br#"{"schemaVersion":1,"id":"simple","version":"1.0","suggests":{"extra":"*"},"conflicts":{"extra":"*"}} "#;
#[test]
fn verified_defaults_do_not_invent_missing_evidence() {
    let mut meta = fabric(SIMPLE).unwrap();
    assert_eq!(meta.sides, Some(vec![Side::Client, Side::Server]));
    assert_eq!(meta.loader_versions, Some(vec![]));
    assert_eq!(meta.java_versions, Some(vec![]));
    assert_eq!(meta.game_constraints, None);
    let subject = Subject::File(read(&jar(&[("fabric.mod.json", SIMPLE)])).file.unwrap().id);
    assert_eq!(
        assess(subject.clone(), &env(), &[meta.clone()]).state,
        State::Unknown
    );
    meta.game_versions = Some(vec![env().game_version]);
    assert_eq!(
        assess(subject.clone(), &env(), &[meta.clone()]).state,
        State::CompatibleMetadata
    );
    let contrary = CompatMetadata {
        loaders: Some(vec![Loader::Forge]),
        ..Default::default()
    };
    assert!(
        assess(subject, &env(), &[meta, contrary])
            .reasons
            .iter()
            .any(|r| r.field == Field::Loader && r.code == Code::ConflictingMetadata)
    );
    for raw in [
        r#"{"id":"simple","version":"1"}"#,
        r#"{"schemaVersion":1,"id":"simple","version":"1","depends":[]}"#,
        r#"{"schemaVersion":1,"id":"simple","version":"1","environment":null}"#,
        r#"{"schemaVersion":1,"id":"simple"}"#,
    ] {
        assert!(fabric(raw.as_bytes()).is_none());
    }
}
#[test]
fn java_requirement_needs_profile_evidence() {
    let meta=fabric(br#"{"schemaVersion":1,"id":"simple","version":"1","depends":{"java":">=21","minecraft":">=1.21- <1.21.2-"}}"#).unwrap();
    let subject = Subject::File(read(&jar(&[("fabric.mod.json", SIMPLE)])).file.unwrap().id);
    let mut profile = env();
    for (version, state) in [
        (None, State::Unknown),
        (Some("17"), State::Incompatible),
        (Some("21"), State::CompatibleMetadata),
    ] {
        profile.java_version = version.map(str::to_string);
        assert_eq!(
            assess(subject.clone(), &profile, std::slice::from_ref(&meta)).state,
            state
        );
    }
}
#[test]
fn nested_modules_follow_active_loader_and_parent_side() {
    let child = jar(&[("fabric.mod.json", SIMPLE)]);
    let parent=jar(&[("fabric.mod.json",br#"{"schemaVersion":1,"id":"parent","version":"1","environment":"server","jars":[{"file":"inner.jar"}]}"#),("inner.jar",&child)]);
    let bytes=jar(&[("fabric.mod.json",br#"{"schemaVersion":1,"id":"root","version":"1","jars":[{"file":"parent.jar"}],"depends":{"simple":"*"}}"#),("quilt.mod.json",br#"{"schema_version":1,"quilt_loader":{"id":"root","version":"1","group":"org.test","jars":["quilt.jar"]}}"#),("parent.jar",&parent),("quilt.jar",&child)]);
    let items = scan(&bytes).unwrap();
    assert_eq!(items.len(), 2);
    let modules = |side| {
        artifact::from_inspections(&items, &Loader::Fabric, side)
            .unwrap()
            .artifact
            .unwrap()
            .modules
    };
    assert!(!modules(Side::Client).contains_key("simple"));
    let server = Environment {
        side: Some(Side::Server),
        ..env()
    };
    let active =
        ArchiveScan::read(read(&bytes), &bytes, &CancellationToken::new(), &server).unwrap();
    assert_eq!(
        artifact::from_inspections(&active, &Loader::Fabric, Side::Server)
            .unwrap()
            .artifact
            .unwrap()
            .modules["simple"],
        "1.0"
    );
}
#[test]
fn archive_integrity_hash_cancel_and_stale_identity() {
    let mut bytes = jar(&[("fabric.mod.json", SIMPLE), ("payload", b"intact")]);
    let data = read(&bytes);
    let wrong = ExpectedHashes {
        sha512: Some("0".repeat(128)),
        ..Default::default()
    };
    let token = CancellationToken::new();
    let result = verified("checked.jar", &bytes, &token, &data.sha256, &wrong).unwrap_err();
    assert_eq!(
        serde_json::to_value(result).unwrap()["code"],
        "HASH_MISMATCH"
    );
    let file = data.file.as_ref().unwrap();
    let mut changed = file.clone();
    changed.hashes = None;
    assert!(!same_file(file, &changed));
    token.cancel();
    assert!(ArchiveScan::read(data, &bytes, &token, &env()).is_err());
    let offset = bytes.windows(6).position(|w| w == b"intact").unwrap();
    bytes[offset] ^= 1;
    assert!(scan(&bytes).is_err());
}
#[test]
fn bounds_include_non_required_and_nested_metadata() {
    let suggests = (0..2050)
        .map(|i| (format!("dep{i}"), "*"))
        .collect::<BTreeMap<_, _>>();
    let raw = serde_json::to_vec(
        &serde_json::json!({"schemaVersion":1,"id":"simple","version":"1","suggests":suggests}),
    )
    .unwrap();
    let err = scan(&jar(&[("fabric.mod.json", &raw)])).unwrap_err();
    assert_eq!(
        serde_json::to_value(err).unwrap()["code"],
        "LOCAL_LIMIT_EXCEEDED"
    );
}
#[test]
fn quilt_and_fml_defaults_respect_their_scope() {
    let quilt=read(&jar(&[("quilt.mod.json",br#"{"schema_version":1,"quilt_loader":{"id":"simple","group":"org.example","version":"1","depends":[{"id":"addon","optional":true}]}}"#)]));
    let meta = artifact::from_inspections(&[quilt], &Loader::Quilt, Side::Client).unwrap();
    assert_eq!(meta.sides, Some(vec![Side::Client, Side::Server]));
    let raw = br#"modLoader="javafml"
loaderVersion="[1,)"
[[mods]]
modId="simple"
version="1"
[[dependencies.simple]]
modId="addon"
"#;
    let neoforge = read(&jar(&[("META-INF/neoforge.mods.toml", raw)]));
    assert_eq!(
        neoforge.dependencies[0].kind,
        modhub::providers::DependencyKind::Required
    );
    let meta = artifact::from_inspections(&[neoforge], &Loader::NeoForge, Side::Client).unwrap();
    assert!(meta.sides.is_none() && meta.loader_versions.is_none());
    let forge = read(&jar(&[("META-INF/mods.toml", raw)]));
    assert!(artifact::from_inspections(&[forge], &Loader::Forge, Side::Client).is_none());
}

#[test]
fn changed_artifact_invalidates_freshness() {
    let mut record = fabric(SIMPLE).unwrap();
    let file = read(&jar(&[("fabric.mod.json", SIMPLE)])).file.unwrap().id;
    let snapshot = InstalledSnapshot::default();
    let revision = Uuid::new_v4();
    let fingerprint = |record: CompatMetadata| {
        compute_freshness_snapshot_with_state_digest(
            &ResolveRequest {
                revision,
                game_version: env().game_version,
                loader: Loader::Fabric,
                roots: &[],
                memberships: &[],
                observations: &[],
            },
            &Inputs {
                metadata: BTreeMap::from([(Subject::File(file.clone()), vec![record])]),
                ..Default::default()
            },
            &ReconciliationRequest {
                policy: &InstallationPolicy::default(),
                relationship_choices: &BTreeSet::new(),
                snapshot: &snapshot,
                removals: &[],
                confirmations: &[],
            },
            None,
        )
        .unwrap()
        .snapshot_fingerprint
    };
    let original = fingerprint(record.clone());
    record.artifact.as_mut().unwrap().sha256 = "0".repeat(64);
    assert_ne!(original, fingerprint(record));
}
