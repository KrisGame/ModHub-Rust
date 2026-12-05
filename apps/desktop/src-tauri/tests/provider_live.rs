use modhub::providers::{
    ContentKind, ContentProvider, Continuation, PageRequest, SearchRequest, Sort, Source,
    SourceError, curseforge::CurseForgeProvider, modrinth::ModrinthProvider,
};
use tokio_util::sync::CancellationToken;

async fn verify(
    provider: &dyn ContentProvider,
    query: &str,
    slug: &str,
) -> Result<(), SourceError> {
    let cancel = CancellationToken::new();
    let request = SearchRequest {
        query: Some(query.into()),
        kind: Some(ContentKind::Mod),
        categories: None,
        game_version: None,
        loader: None,
        license: None,
        environment: None,
        release_channel: None,
        sort: Sort::Relevance,
        locale: None,
        page: PageRequest::Offset {
            offset: 0,
            limit: 5.try_into().unwrap(),
        },
    };
    let search = provider
        .search(request.clone(), cancel.child_token())
        .await?;
    let mut candidates = search.items;
    if provider.source() == Source::Curseforge {
        assert!(candidates.iter().all(|project| {
            project
                .kinds
                .as_ref()
                .is_some_and(|kinds| kinds.contains(&ContentKind::Mod))
        }));
        let Continuation::Next { page } = search.continuation.clone() else {
            return Err(SourceError::InvalidResponse);
        };
        let next = provider
            .search(SearchRequest { page, ..request }, cancel.child_token())
            .await?;
        assert!(!next.items.is_empty());
        assert!(
            next.items
                .iter()
                .any(|entry| candidates.iter().all(|previous| entry.id != previous.id))
        );
        println!("VERIFIED CurseForge authorization, content kind, and continuation");
        candidates.extend(next.items);
    }
    let selected = if provider.source() == Source::Curseforge {
        candidates.first()
    } else {
        candidates
            .iter()
            .find(|project| project.slug.as_deref() == Some(slug))
    };
    let id = selected.ok_or(SourceError::NotFound)?.id.clone();
    let project = provider.project(id.clone(), cancel.child_token()).await?;
    assert_eq!(project.id, id);
    assert_eq!(project.id.0.source(), provider.source());
    let page = if provider.source() == Source::Modrinth {
        PageRequest::Unpaged
    } else {
        PageRequest::Offset {
            offset: 0,
            limit: 5.try_into().unwrap(),
        }
    };
    if provider.source() == Source::Curseforge {
        assert!(
            provider
                .project_description(id.clone(), cancel.child_token())
                .await?
                .is_some_and(|text| !text.trim().is_empty())
        );
    } else {
        assert!(
            !provider
                .project_members(id.clone(), cancel.child_token())
                .await?
                .is_empty()
        );
    }
    let versions = provider
        .versions(id.clone(), page, cancel.child_token())
        .await?;
    let version = versions.items.first().ok_or(SourceError::InvalidResponse)?;
    let files = provider
        .files(version.id.clone(), cancel.child_token())
        .await?;
    assert!(!files.is_empty());
    let dependencies = provider
        .dependencies(version.id.clone(), cancel.child_token())
        .await?;
    assert!(dependencies.iter().all(|edge| edge.origin == version.id));
    if provider.source() == Source::Curseforge {
        provider
            .file_changelog(id, version.id.clone(), cancel.child_token())
            .await?;
        println!("VERIFIED CurseForge description and file changelog endpoints");
        assert!(!provider.categories(cancel.child_token()).await?.is_empty());
        let hashes = files
            .iter()
            .filter_map(|file| file.hashes.as_ref())
            .map(Vec::len)
            .sum::<usize>();
        assert!(hashes > 0);
        println!("VERIFIED CurseForge: {hashes} file hashes");
    }
    println!(
        "VERIFIED {:?}: {} versions, {} files, {} dependencies",
        provider.source(),
        versions.items.len(),
        files.len(),
        dependencies.len()
    );
    Ok(())
}

#[test]
#[ignore = "explicit authorization for live Modrinth metadata requests"]
fn modrinth_live() -> Result<(), SourceError> {
    tauri::async_runtime::block_on(verify(&ModrinthProvider::new()?, "Sodium", "sodium"))
}

#[test]
#[ignore = "requires a locally configured authorized CurseForge key"]
fn curseforge_live() -> Result<(), SourceError> {
    tauri::async_runtime::block_on(verify(&CurseForgeProvider::from_env()?, "JEI", "jei"))
}

#[test]
#[ignore = "explicit authorization for selected live dependency metadata"]
fn modrinth_dependency_evidence_live() -> Result<(), SourceError> {
    use modhub::{
        dependencies::{
            DependencyObservation, EvidenceStatus, RelationKind,
            discovery::DiscoveryCatalog,
            evaluation::{ReverseCoverage, ReverseIndex, evaluate},
        },
        providers::{ProjectId, SourceId, VersionId},
    };

    tauri::async_runtime::block_on(async {
        let provider = ModrinthProvider::new()?;
        let cancel = CancellationToken::new();
        let id = |value: &str| SourceId::Modrinth(value.to_owned().try_into().unwrap());
        let mut catalog = DiscoveryCatalog::default();
        let subject = provider
            .project(ProjectId(id("MehxyiU4")), cancel.child_token())
            .await?;
        let version = VersionId(id("w3EpQ8Oq"));
        let declarations = provider
            .dependencies(version.clone(), cancel.child_token())
            .await?;
        let declarations = declarations
            .into_iter()
            .map(|edge| DependencyObservation::from_provider(&subject.id, &version, edge))
            .collect::<Result<Vec<_>, _>>()?;
        let targets = ["5sy6g3kz", "46KJle7n"].map(|key| ProjectId(id(key)));
        for target in &targets {
            catalog.observe(
                &provider
                    .project(target.clone(), cancel.child_token())
                    .await?,
            );
        }
        let description = subject
            .provenance
            .source_metadata
            .get("body")
            .and_then(serde_json::Value::as_str)
            .ok_or(SourceError::InvalidResponse)?;
        let start = std::time::Instant::now();
        let suggestions = evaluate(&catalog.discover(
            &subject.id,
            description,
            subject.provenance.fetched_at_unix_ms,
        ));
        let elapsed = start.elapsed().as_micros();
        for target in &targets {
            assert!(
                suggestions
                    .iter()
                    .any(|row| row.target.project.as_ref() == Some(target)
                        && row.kind == RelationKind::Required
                        && row.kind_status == EvidenceStatus::Inferred)
            );
        }
        let unbound = suggestions
            .iter()
            .filter(|row| row.target.project.is_none())
            .count();
        let uncertain = suggestions
            .iter()
            .filter(|row| {
                row.target.project.is_none() || row.kind_status == EvidenceStatus::Unknown
            })
            .count();
        let declared_targets = evaluate(&declarations)
            .iter()
            .filter(|row| {
                row.target
                    .project
                    .as_ref()
                    .is_some_and(|target| targets.contains(target))
                    && row.kind == RelationKind::Required
                    && row.kind_status == EvidenceStatus::Confirmed
            })
            .count();
        let mut warm: Vec<_> = (0..100)
            .map(|_| {
                let start = std::time::Instant::now();
                std::hint::black_box(evaluate(&catalog.discover(
                    &subject.id,
                    description,
                    subject.provenance.fetched_at_unix_ms,
                )));
                start.elapsed().as_micros()
            })
            .collect();
        warm.sort_unstable();
        println!(
            "real Cataclysmic Combat: version declarations={}, {declared_targets}/2 named targets declared required, 2/2 textual candidates, {uncertain}/{} uncertain observations ({unbound} without a bound target), discovery us cold={elapsed} warm p50={} p95={}",
            declarations.len(),
            suggestions.len(),
            warm[50],
            warm[95]
        );

        let jer = ProjectId(id("uEfK2CXF"));
        let jei = ProjectId(id("u6dRKJwZ"));
        let version = VersionId(id("YeJizbIC"));
        let observations = provider
            .dependencies(version.clone(), cancel.child_token())
            .await?
            .into_iter()
            .map(|edge| DependencyObservation::from_provider(&jer, &version, edge))
            .collect::<Result<Vec<_>, _>>()?;
        let rows = evaluate(&observations);
        let forward = observations.first().ok_or(SourceError::InvalidResponse)?;
        let mut reverse = ReverseIndex::default();
        reverse.replace(forward.origin.clone(), &rows);
        let result = reverse.read(&jei, &catalog, None);
        assert_eq!(result.coverage, ReverseCoverage::Partial);
        assert!(
            result
                .entries
                .iter()
                .any(|entry| entry.observation.origin.project == jer
                    && entry.observation.kind == RelationKind::Required
                    && entry.observation.kind_status == EvidenceStatus::Confirmed)
        );
        println!(
            "real JEI: {} observed dependents via JER version metadata; coverage=partial",
            result.entries.len()
        );
        Ok(())
    })
}
