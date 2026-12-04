use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU32,
    sync::{Arc, Mutex},
    time::Duration,
};

use modhub::providers::{
    Continuation, DownloadAccess, FileHash, FileId, GameVersion, Operation, Pagination,
    ReleaseChannel, VersionId,
};

use super::*;

const VERSION_LIMIT: u32 = 2_000;
const PAGE_SIZE: NonZeroU32 = NonZeroU32::new(32).unwrap();
const CHANGELOG_BUDGET: usize = 2 * 1024 * 1024;

pub(super) struct ProjectViews {
    current: Mutex<Option<Arc<View>>>,
    requests: Semaphore,
}

struct View {
    id: Uuid,
    project: ProjectId,
    cancel: CancellationToken,
    versions: Mutex<KnownVersions>,
}

#[derive(Default)]
struct KnownVersions {
    changelogs: HashMap<VersionId, Option<String>>,
    bytes: usize,
}

impl Drop for ProjectViews {
    fn drop(&mut self) {
        if let Ok(Some(view)) = self.current.get_mut() {
            view.cancel.cancel();
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ProjectRequest {
    Overview { view: Uuid },
    Versions { view: Uuid, offset: u32 },
    Files { view: Uuid, version: VersionId },
}

#[derive(Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum ProjectData {
    Overview {
        project: Box<Card>,
        description: Option<String>,
        license: Option<String>,
        links: Vec<Link>,
        gallery: Vec<Image>,
    },
    Versions {
        versions: Vec<ProjectVersion>,
        next: Option<u32>,
    },
    Files {
        files: Vec<ProjectFile>,
        changelog: Option<String>,
    },
}

#[derive(Serialize)]
pub(crate) struct Link {
    kind: LinkKind,
    url: String,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum LinkKind {
    Website,
    Source,
    Issues,
    Wiki,
}

#[derive(Serialize)]
pub(crate) struct Image {
    url: String,
    caption: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ProjectVersion {
    id: VersionId,
    name: Option<String>,
    number: Option<String>,
    game_versions: Option<Vec<GameVersion>>,
    loaders: Option<Vec<Loader>>,
    channel: Option<ReleaseChannel>,
    published_at_unix_ms: Option<u64>,
}

#[derive(Serialize)]
pub(crate) struct ProjectFile {
    id: FileId,
    filename: String,
    size_bytes: Option<u64>,
    hashes: Vec<FileHash>,
    policy: FilePolicy,
    manual_url: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum FilePolicy {
    Direct,
    Manual,
    Blocked,
    Unknown,
}

impl ProjectViews {
    pub(super) fn new() -> Self {
        Self {
            current: Mutex::new(None),
            requests: Semaphore::new(2),
        }
    }

    fn open(
        &self,
        id: Uuid,
        project: ProjectId,
        parent: &CancellationToken,
    ) -> Result<Arc<View>, SourceError> {
        if id.get_version() != Some(uuid::Version::Random)
            || id.get_variant() != uuid::Variant::RFC4122
            || !bounded_id(&project.0)
        {
            return Err(SourceError::InvalidRequest);
        }
        let mut current = self.current.lock().unwrap();
        if let Some(view) = current.as_ref().filter(|view| view.id == id) {
            return if view.project == project {
                Ok(view.clone())
            } else {
                Err(SourceError::InvalidRequest)
            };
        }
        let view = Arc::new(View {
            id,
            project,
            cancel: parent.child_token(),
            versions: Mutex::default(),
        });
        if let Some(old) = current.replace(view.clone()) {
            old.cancel.cancel();
        }
        Ok(view)
    }

    fn get(&self, id: Uuid) -> Result<Arc<View>, SourceError> {
        self.current
            .lock()
            .unwrap()
            .as_ref()
            .filter(|view| view.id == id)
            .cloned()
            .ok_or(SourceError::Cancelled)
    }

    pub(super) fn close(&self, id: Uuid) {
        let mut current = self.current.lock().unwrap();
        if current.as_ref().is_some_and(|view| view.id == id) {
            current.take().unwrap().cancel.cancel();
        }
    }
}

impl Catalog {
    pub(crate) fn start_project_view(
        &self,
        view: Uuid,
        project: ProjectId,
    ) -> Result<(), AppError> {
        self.project_views.open(view, project, &self.closed)?;
        Ok(())
    }

    pub(crate) fn close_project_view(&self, view: Uuid) {
        self.project_views.close(view);
    }

    pub(crate) async fn read_project_view(
        &self,
        request: ProjectRequest,
    ) -> Result<ProjectData, AppError> {
        let view = match &request {
            ProjectRequest::Overview { view }
            | ProjectRequest::Versions { view, .. }
            | ProjectRequest::Files { view, .. } => self.project_views.get(*view)?,
        };
        let provider = self
            .providers
            .iter()
            .find(|(source, _)| *source == view.project.0.source())
            .unwrap()
            .1
            .as_ref()
            .map_err(|error| error.clone())?;
        let response = with_cancellation(&view.cancel, async {
            let _slot = self
                .project_views
                .requests
                .try_acquire()
                .map_err(|_| SourceError::Unavailable)?;
            tokio::time::timeout(Duration::from_secs(30), async {
                match request {
                    ProjectRequest::Overview { .. } => {
                        let project = provider
                            .project(view.project.clone(), view.cancel.child_token())
                            .await?;
                        if project.id != view.project {
                            return Err(SourceError::InvalidResponse);
                        }
                        Ok(project_details(&project))
                    }
                    ProjectRequest::Versions { offset, .. } => {
                        project_versions(provider.as_ref(), &view, offset).await
                    }
                    ProjectRequest::Files { version, .. } => {
                        project_files(provider.as_ref(), &view, version).await
                    }
                }
            })
            .await
            .map_err(|_| SourceError::Timeout)?
        })
        .await?;
        Ok(response)
    }
}

async fn project_versions(
    provider: &dyn ContentProvider,
    view: &View,
    offset: u32,
) -> Result<ProjectData, SourceError> {
    let page = match provider.capabilities().version_pagination {
        Pagination::Unpaged if offset == 0 => PageRequest::Unpaged,
        Pagination::Offset { max_limit, .. } if offset < VERSION_LIMIT => PageRequest::Offset {
            offset,
            limit: max_limit.min(PAGE_SIZE),
        },
        _ => return Err(SourceError::InvalidRequest),
    };
    if !provider
        .capabilities()
        .operations
        .contains(&Operation::Versions)
    {
        return Err(SourceError::Unsupported(Operation::Versions));
    }
    let result = provider
        .versions(view.project.clone(), page, view.cancel.child_token())
        .await?;
    let mut known = view.versions.lock().unwrap();
    let mut in_page = HashSet::new();
    let mut versions = Vec::new();
    for version in result
        .items
        .into_iter()
        .take((VERSION_LIMIT - offset) as usize)
    {
        if version.project != view.project
            || version.id.0.source() != view.project.0.source()
            || !bounded_id(&version.id.0)
        {
            return Err(SourceError::InvalidResponse);
        }
        if in_page.insert(version.id.clone())
            && (known.changelogs.contains_key(&version.id)
                || known.changelogs.len() < VERSION_LIMIT as usize)
        {
            if !known.changelogs.contains_key(&version.id) {
                let changelog =
                    metadata_text(&version.provenance.source_metadata, "changelog", 32_000)
                        .filter(|text| known.bytes + text.len() <= CHANGELOG_BUDGET);
                known.bytes += changelog.as_ref().map_or(0, String::len);
                known.changelogs.insert(version.id.clone(), changelog);
            }
            versions.push(ProjectVersion {
                id: version.id,
                name: version.name.map(|text| bounded_text(&text, 200)),
                number: version.version_number.map(|text| bounded_text(&text, 120)),
                game_versions: version.game_versions.map(|mut versions| {
                    versions.truncate(256);
                    versions
                }),
                loaders: version.loaders.map(|mut loaders| {
                    loaders.truncate(16);
                    loaders
                }),
                channel: version.channel,
                published_at_unix_ms: version.published_at_unix_ms,
            });
        }
    }
    let next = match result.continuation {
        Continuation::Next {
            page: PageRequest::Offset { offset: next, .. },
        } if next > offset && next < VERSION_LIMIT => Some(next),
        _ => None,
    };
    Ok(ProjectData::Versions { versions, next })
}

async fn project_files(
    provider: &dyn ContentProvider,
    view: &View,
    version: VersionId,
) -> Result<ProjectData, SourceError> {
    let changelog = view
        .versions
        .lock()
        .unwrap()
        .changelogs
        .get(&version)
        .ok_or(SourceError::InvalidRequest)?
        .clone();
    let files = provider
        .files(version.clone(), view.cancel.child_token())
        .await?
        .into_iter()
        .take(64)
        .map(|file| {
            if file.id.version != version {
                return Err(SourceError::InvalidResponse);
            }
            let (policy, manual_url) = match file.download {
                DownloadAccess::Direct { .. } => (FilePolicy::Direct, None),
                DownloadAccess::Manual { official_url } => {
                    (FilePolicy::Manual, safe_project_link(&official_url))
                }
                DownloadAccess::Blocked => (FilePolicy::Blocked, None),
                DownloadAccess::Unknown => (FilePolicy::Unknown, None),
            };
            Ok(ProjectFile {
                id: file.id,
                filename: bounded_text(&file.filename, 256),
                size_bytes: file.size_bytes,
                hashes: file
                    .hashes
                    .unwrap_or_default()
                    .into_iter()
                    .take(8)
                    .collect(),
                policy,
                manual_url,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(ProjectData::Files { files, changelog })
}

fn project_details(project: &Project) -> ProjectData {
    let source = project.id.0.source();
    let meta = &project.provenance.source_metadata;
    let website = project
        .provenance
        .official_url
        .as_deref()
        .and_then(safe_project_link)
        .or_else(|| {
            let SourceId::Modrinth(id) = &project.id.0 else {
                return None;
            };
            let route = match project.kinds.as_ref()?.first()? {
                ContentKind::Mod => "mod",
                ContentKind::Modpack => "modpack",
                ContentKind::ResourcePack => "resourcepack",
                ContentKind::ShaderPack => "shader",
                ContentKind::DataPack => "datapack",
                _ => return None,
            };
            let mut url = reqwest::Url::parse("https://modrinth.com").ok()?;
            url.path_segments_mut().ok()?.extend([route, id.as_str()]);
            Some(url.into())
        });
    let links = [
        (LinkKind::Website, website),
        (
            LinkKind::Source,
            metadata_link(project, "source_url", "sourceUrl"),
        ),
        (
            LinkKind::Issues,
            metadata_link(project, "issues_url", "issuesUrl"),
        ),
        (
            LinkKind::Wiki,
            metadata_link(project, "wiki_url", "wikiUrl"),
        ),
    ]
    .into_iter()
    .filter_map(|(kind, url)| Some(Link { kind, url: url? }))
    .collect();
    let (gallery, url_key) = match source {
        Source::Modrinth => ("gallery", "url"),
        Source::Curseforge => ("screenshots", "url"),
        Source::Local => ("", ""),
    };
    let mut seen = HashSet::new();
    let gallery = meta
        .get(gallery)
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let url = catalog_image(entry[url_key].as_str()?, source)?;
            if !seen.insert(url.clone()) {
                return None;
            }
            let caption = entry["title"].as_str().map(|text| bounded_text(text, 160));
            Some(Image { url, caption })
        })
        .take(24)
        .collect();
    ProjectData::Overview {
        project: Box::new(card_from_project(project)),
        description: metadata_text(meta, "body", 64_000).or_else(|| {
            project
                .summary
                .as_deref()
                .map(|text| bounded_text(text, 2_000))
        }),
        license: project
            .license
            .as_deref()
            .map(|text| bounded_text(text, 120)),
        links,
        gallery,
    }
}

fn metadata_link(project: &Project, modrinth: &str, curseforge: &str) -> Option<String> {
    let key = match project.id.0.source() {
        Source::Modrinth => modrinth,
        Source::Curseforge => curseforge,
        Source::Local => return None,
    };
    safe_project_link(project.provenance.source_metadata.get(key)?.as_str()?)
}

fn metadata_text(
    meta: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
    limit: usize,
) -> Option<String> {
    let value = meta.get(key)?.as_str()?;
    (!value.trim().is_empty()).then(|| bounded_text(value, limit))
}

fn bounded_text(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

pub(crate) fn safe_project_link(raw: &str) -> Option<String> {
    if raw.len() > 2_048
        || !raw.starts_with("https://")
        || raw.chars().any(|ch| ch.is_control() || ch == '\\')
    {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    let domain = url.domain()?.trim_end_matches('.');
    (url.scheme() == "https"
        && domain.contains('.')
        && !domain.ends_with(".localhost")
        && !domain.ends_with(".local")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn id(source: &str) -> ProjectId {
        let value = if source == "modrinth" {
            json!("Example")
        } else {
            json!(1)
        };
        serde_json::from_value(json!({"source": source, "id": value})).unwrap()
    }

    #[test]
    fn switching_project_source_cancels_the_old_view_but_its_close_is_harmless() {
        let views = ProjectViews::new();
        let parent = CancellationToken::new();
        let first = views.open(Uuid::new_v4(), id("modrinth"), &parent).unwrap();
        let second = views
            .open(Uuid::new_v4(), id("curseforge"), &parent)
            .unwrap();
        views.close(first.id);
        assert!(first.cancel.is_cancelled());
        assert_eq!(views.get(second.id).unwrap().project, id("curseforge"));
        assert!(!second.cancel.is_cancelled());
        assert!(matches!(
            views.open(second.id, id("modrinth"), &parent),
            Err(SourceError::InvalidRequest)
        ));
        views.close(second.id);
        assert!(second.cancel.is_cancelled());
        assert!(matches!(views.get(second.id), Err(SourceError::Cancelled)));
    }

    #[test]
    fn project_metadata_omits_foreign_gallery_urls_and_private_navigation() {
        let project: Project = serde_json::from_value(json!({
            "id": id("modrinth"),
            "title": "Project fixture",
            "kinds": ["mod"],
            "provenance": {"source_metadata":{
                "source_url": "https://example.org/repository",
                "issues_url": "https://user:password@example.org/issues",
                "wiki_url": "file:///test",
                "gallery":[
                    {"url":"https://cdn.modrinth.com/fixture.png","title":"Fixture"},
                    {"url":"https://elsewhere.invalid/fixture.png"},
                    {"url":"https://cdn.modrinth.com/fixture.png"}
                ]
            }}
        }))
        .unwrap();
        let data = serde_json::to_value(project_details(&project)).unwrap();
        assert_eq!(data["links"].as_array().unwrap().len(), 2);
        assert_eq!(data["gallery"].as_array().unwrap().len(), 1);
        assert!(data["description"].is_null());
        assert_eq!(data["links"][1]["url"], "https://example.org/repository");
        for invalid in [
            "file:///test",
            "http://example.org",
            "https://127.0.0.1/test",
            "https://host.local/test",
            "https://user@example.org",
            "https://example.org:8443",
        ] {
            assert!(safe_project_link(invalid).is_none());
        }
    }
}
