use std::io::Write;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use super::*;

fn zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut zip = ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, body) in entries {
        zip.start_file(
            *name,
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
        )
        .unwrap();
        zip.write_all(body).unwrap();
    }
    zip.finish().unwrap();
}

async fn index(dir: &tempfile::TempDir, names: &[&str]) -> Result<LocalProvider, SourceError> {
    LocalProvider::index(
        LocalProvider::open_root(dir.path()).unwrap(),
        names.iter().map(PathBuf::from).collect(),
        CancellationToken::new(),
    )
    .await
}

fn run(test: impl Future<Output = ()>) {
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(8), test)
            .await
            .unwrap();
    });
}

#[test]
fn mismatched_filename_uses_fabric_metadata_and_hashes() {
    run(async {
        let dir = tempfile::tempdir().unwrap();
        zip(&dir.path().join("unrelated-1.10.zip"), &[("fabric.mod.json",
            br#"{"schemaVersion":1,"id":"example","name":"Example","version":"2.0","depends":{"minecraft":"1.21.1","other":[">=1","<=3"]}}"#)]);
        let original = std::fs::read(dir.path().join("unrelated-1.10.zip")).unwrap();
        let provider = index(&dir, &["unrelated-1.10.zip"]).await.unwrap();
        let cancel = CancellationToken::new();
        let page = provider
            .search(
                SearchRequest {
                    query: Some("example".into()),
                    kind: Some(ContentKind::Mod),
                    categories: None,
                    game_version: Some(GameVersion(external("1.21.1".into()).unwrap())),
                    loader: Some(Loader::Fabric),
                    license: None,
                    environment: None,
                    release_channel: None,
                    sort: Sort::Relevance,
                    locale: None,
                    page: PageRequest::Offset {
                        offset: 0,
                        limit: NonZeroU32::MIN,
                    },
                },
                cancel.clone(),
            )
            .await
            .unwrap();
        let project = provider
            .project(page.items[0].id.clone(), cancel.clone())
            .await
            .unwrap();
        assert_eq!(project.id.0.source(), Source::Local);
        assert_eq!(project.title, "Example");
        let versions = provider
            .versions(project.id, PageRequest::Unpaged, cancel.clone())
            .await
            .unwrap();
        let version = &versions.items[0];
        assert_eq!(version.version_number.as_deref(), Some("2.0"));
        let dependencies = provider
            .dependencies(version.id.clone(), cancel.clone())
            .await
            .unwrap();
        assert_eq!(dependencies.len(), 2);
        assert_eq!(
            dependencies[1].constraint.as_deref(),
            Some(r#"[">=1","<=3"]"#)
        );
        assert!(dependencies[1].target_project.is_none());
        let file = provider
            .files(version.id.clone(), cancel.clone())
            .await
            .unwrap()
            .remove(0);
        assert!(
            dependencies
                .iter()
                .all(|edge| edge.origin_file.as_ref() == Some(&file.id))
        );
        let sha = file.hashes.as_ref().unwrap()[0].clone();
        assert_eq!(
            sha.digest.as_str(),
            hex::encode(sha1::Sha1::digest(&original))
        );
        assert_eq!(
            file.hashes.as_ref().unwrap()[1].digest.as_str(),
            hex::encode(Sha512::digest(&original))
        );
        assert_eq!(
            provider
                .resolve_hash(sha, cancel.clone())
                .await
                .unwrap()
                .as_slice(),
            std::slice::from_ref(&file)
        );
        assert_eq!(
            provider
                .download_metadata(file.id.clone(), cancel)
                .await
                .unwrap(),
            file
        );
        assert_eq!(
            std::fs::read(dir.path().join("unrelated-1.10.zip")).unwrap(),
            original
        );
    });
}

#[test]
fn local_archive_runtime_constraints_reach_resolver_in_native_syntax() {
    use crate::dependencies::{
        compatibility::{Field, Inputs, Side, State, versions::Verdict},
        graph::{EdgeRole, Problem, Selection},
        resolver::{ResolveRequest, Resolver},
    };

    run(async {
        let dir = tempfile::tempdir().unwrap();
        zip(&dir.path().join("runtime.jar"), &[("fabric.mod.json",
            br#"{"schemaVersion":1,"id":"runtime","version":"2.0","depends":{"minecraft":[">=1.20 <1.21","1.21.1"],"java":">=21","fabricloader":">=0.16"}}"#)]);
        let provider = index(&dir, &["runtime.jar"]).await.unwrap();
        let item = &provider.items[0];
        let roots = [Selection {
            project: item.project.id.clone(),
            version: item.version.id.clone(),
            file: Some(item.file.id.clone()),
        }];
        let resolver =
            Resolver::new([&provider as &dyn ContentProvider], Default::default()).unwrap();
        let result = resolver
            .resolve_compatible(
                ResolveRequest {
                    revision: uuid::Uuid::nil(),
                    roots: &roots,
                    game_version: GameVersion(external("1.20.1".into()).unwrap()),
                    loader: Loader::Fabric,
                    memberships: &[],
                    observations: &[],
                },
                &Inputs {
                    side: Some(Side::Client),
                    java_version: Some("17".into()),
                    loader_version: Some("0.16.3".into()),
                    ..Default::default()
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let report = result.compatibility.unwrap();
        assert_eq!(report.state, State::Incompatible);
        assert_eq!(result.graph.edges.len(), 3);
        assert!(
            result
                .graph
                .edges
                .iter()
                .all(|edge| edge.role == EdgeRole::Runtime)
        );
        assert!(
            matches!(report.findings.as_slice(), [finding] if matches!(&finding.issue.problem,
            Problem::RuntimeConstraint { field: Field::Java, verdict: Verdict::Mismatch, actual, .. }
                if actual.as_deref() == Some("17")))
        );
    });
}

#[test]
fn mixed_descriptors_and_pack_kinds_preserve_unknowns() {
    run(async {
        let dir = tempfile::tempdir().unwrap();
        zip(&dir.path().join("mixed.jar"), &[
            ("META-INF/mods.toml", b"[[mods]]\nmodId='a'\nversion='1'\n[[dependencies.a]]\nmodId='minecraft'\nmandatory=true\nversionRange='[1.20,)'"),
            ("META-INF/neoforge.mods.toml", b"[[mods]]\nmodId='b'\nversion='2'\n[[dependencies.b]]\nmodId='neo'\ntype='discouraged'"),
            ("quilt.mod.json", br#"{"schema_version":1,"quilt_loader":{"id":"c","version":"3","depends":[{"id":"q","versions":"*","unless":"r"}]}}"#),
        ]);
        zip(
            &dir.path().join("packs.zip"),
            &[
                (
                    "pack.mcmeta",
                    br#"{"pack":{"pack_format":48,"description":"fixture"}}"#,
                ),
                ("assets/example/a", b""),
                ("data/example/b", b""),
                ("shaders/final.fsh", b""),
            ],
        );
        zip(&dir.path().join("plain.jar"), &[("readme", b"unknown")]);
        std::fs::write(dir.path().join("not-archive.bin"), b"abc").unwrap();
        let provider = index(
            &dir,
            &["mixed.jar", "packs.zip", "plain.jar", "not-archive.bin"],
        )
        .await
        .unwrap();
        let mixed = &provider.items[0];
        assert_eq!(
            mixed.version.loaders,
            Some(vec![Loader::Forge, Loader::NeoForge, Loader::Quilt])
        );
        assert_eq!(mixed.version.version_number, None);
        assert_eq!(mixed.version.game_versions, None);
        assert_eq!(mixed.dependencies.len(), 3);
        assert_eq!(
            mixed.dependencies[2].kind,
            DependencyKind::Other("conditional".into())
        );
        assert_eq!(
            provider.items[1].project.kinds,
            Some(vec![
                ContentKind::ResourcePack,
                ContentKind::DataPack,
                ContentKind::ShaderPack
            ])
        );
        assert_eq!(provider.items[2].project.kinds, None);
        assert_eq!(
            provider.items[3].file.hashes.as_ref().unwrap()[0]
                .digest
                .as_str(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    });
}

#[test]
fn rejects_corrupt_metadata_and_bounds_archive_reads() {
    run(async {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("broken.jar"), b"PK\x03\x04garbage").unwrap();
        zip(&dir.path().join("bad.jar"), &[("fabric.mod.json", b"{")]);
        let bytes = vec![b'x'; archive::METADATA_LIMIT as usize + 1];
        zip(
            &dir.path().join("large.jar"),
            &[("fabric.mod.json", &bytes)],
        );
        let entries = (0..=archive::ENTRY_LIMIT)
            .map(|i| format!("entry-{i}"))
            .collect::<Vec<_>>();
        let entries = entries
            .iter()
            .map(|name| (name.as_str(), b"".as_slice()))
            .collect::<Vec<_>>();
        zip(&dir.path().join("many.zip"), &entries);
        for (name, expected) in [
            ("broken.jar", SourceError::InvalidResponse),
            ("bad.jar", SourceError::InvalidResponse),
            ("large.jar", SourceError::LocalLimitExceeded),
            ("many.zip", SourceError::LocalLimitExceeded),
        ] {
            assert_eq!(index(&dir, &[name]).await.err(), Some(expected));
        }
    });
}

#[test]
fn path_boundary_errors_and_cancellation() {
    run(async {
        let dir = tempfile::tempdir().unwrap();
        zip(
            &dir.path().join("unsafe.zip"),
            &[("../untrusted.txt", b"fixture")],
        );
        for (name, expected) in [
            ("unsafe.zip", SourceError::UnsafeArchive),
            ("../outside.jar", SourceError::InvalidRequest),
            ("missing.jar", SourceError::NotFound),
            ("name:stream", SourceError::InvalidRequest),
        ] {
            assert_eq!(index(&dir, &[name]).await.err(), Some(expected));
        }
        let token = CancellationToken::new();
        token.cancel();
        let root = LocalProvider::open_root(dir.path()).unwrap();
        assert_eq!(
            LocalProvider::index(root, vec!["missing.jar".into()], token)
                .await
                .err(),
            Some(SourceError::Cancelled)
        );
    });
}

#[test]
fn batch_and_file_bounds_reject_before_reading_contents() {
    run(async {
        let dir = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(dir.path().join("oversized.jar")).unwrap();
        file.set_len(archive::ARCHIVE_LIMIT + 1).unwrap();
        assert_eq!(
            index(&dir, &["oversized.jar"]).await.err(),
            Some(SourceError::LocalLimitExceeded)
        );
        assert_eq!(
            index(&dir, &["missing.jar"; MAX_FILES + 1]).await.err(),
            Some(SourceError::LocalLimitExceeded)
        );
    });
}

#[cfg(unix)]
#[test]
fn symlinks_to_another_directory_are_denied() {
    run(async {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("outside.jar"), b"outside").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("redirect")).unwrap();
        assert!(index(&root, &["redirect/outside.jar"]).await.is_err());
    });
}

#[cfg(windows)]
#[test]
fn junction_to_another_directory_is_denied() {
    run(async {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("outside.jar"), b"outside").unwrap();
        let script = "$ErrorActionPreference='Stop'; $null=New-Item -ItemType Junction -Path $env:MODHUB_FIXTURE_LINK -Target $env:MODHUB_FIXTURE_TARGET";
        let link = root.path().join("redirect");
        let status = std::process::Command::new("pwsh")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("MODHUB_FIXTURE_LINK", &link)
            .env("MODHUB_FIXTURE_TARGET", outside.path())
            .status()
            .unwrap();
        assert!(status.success());
        let denied = index(&root, &["redirect/outside.jar"]).await;
        std::fs::remove_dir(link).unwrap();
        assert!(denied.is_err());
    });
}
