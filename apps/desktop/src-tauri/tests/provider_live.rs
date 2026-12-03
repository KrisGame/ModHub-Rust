use modhub::providers::{
    ContentKind, ContentProvider, PageRequest, SearchRequest, Sort, Source, SourceError,
    curseforge::CurseForgeProvider, modrinth::ModrinthProvider,
};
use tokio_util::sync::CancellationToken;

async fn verify(
    provider: &dyn ContentProvider,
    query: &str,
    slug: &str,
) -> Result<(), SourceError> {
    let cancel = CancellationToken::new();
    let search = provider
        .search(
            SearchRequest {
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
            },
            cancel.child_token(),
        )
        .await?;
    let id = search
        .items
        .into_iter()
        .find(|project| project.slug.as_deref() == Some(slug))
        .ok_or(SourceError::NotFound)?
        .id;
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
    let versions = provider.versions(id, page, cancel.child_token()).await?;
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
        assert!(!provider.categories(cancel.child_token()).await?.is_empty());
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
    tauri::async_runtime::block_on(verify(
        &CurseForgeProvider::from_env()?,
        "Just Enough Items",
        "jei",
    ))
}
