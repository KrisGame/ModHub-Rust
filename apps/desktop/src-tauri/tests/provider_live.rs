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
