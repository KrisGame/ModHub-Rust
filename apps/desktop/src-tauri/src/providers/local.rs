use std::{
    io::Read,
    path::{Component, Path, PathBuf},
};

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt, OpenOptionsSyncExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use sha2::{Digest, Sha512};

use super::*;
use archive::{check_cancel, io_error};

mod archive;
mod metadata;
#[cfg(test)]
mod tests;

const MAX_FILES: usize = 32;
const MAX_BATCH_BYTES: u64 = 256 * 1024 * 1024;

struct Item {
    project: Project,
    version: Version,
    file: File,
    dependencies: Vec<Dependency>,
}

/// Read-only snapshot of explicitly selected files. Rebuild to observe changes.
pub struct LocalProvider {
    items: Vec<Item>,
    capabilities: Capabilities,
}

impl LocalProvider {
    /// The caller supplies a trusted, already authorized root. Every component
    /// below it is opened relative to a directory handle with no link following.
    pub async fn index(
        root: Dir,
        files: Vec<PathBuf>,
        cancel: CancellationToken,
    ) -> Result<Self, SourceError> {
        static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        if files.len() > MAX_FILES {
            return Err(SourceError::LocalLimitExceeded);
        }
        let permit = with_cancellation(&cancel, async {
            WORKERS
                .acquire()
                .await
                .map_err(|_| SourceError::LocalReadFailed)
        })
        .await?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut items = Vec::new();
            let mut budget = MAX_BATCH_BYTES;
            for path in files {
                check_cancel(&cancel)?;
                let item = inspect(&root, &path, &mut budget, &cancel)?;
                if !items
                    .iter()
                    .any(|previous: &Item| previous.file.id == item.file.id)
                {
                    items.push(item);
                }
            }
            check_cancel(&cancel)?;
            Ok(Self {
                items,
                capabilities: Capabilities {
                    operations: vec![
                        Operation::Search,
                        Operation::Project,
                        Operation::Versions,
                        Operation::Files,
                        Operation::Dependencies,
                        Operation::ResolveHash,
                        Operation::DownloadMetadata,
                    ],
                    content_kinds: vec![
                        ContentKind::Mod,
                        ContentKind::ResourcePack,
                        ContentKind::ShaderPack,
                        ContentKind::DataPack,
                    ],
                    search_filters: vec![Filter::ContentKind, Filter::GameVersion, Filter::Loader],
                    search_sorts: vec![Sort::Relevance, Sort::Title],
                    search_pagination: Pagination::Offset {
                        max_offset: None,
                        max_limit: NonZeroU32::new(32).unwrap(),
                    },
                    version_pagination: Pagination::Unpaged,
                    dependent_pagination: Pagination::Unpaged,
                    distribution: Distribution::LocalOnly,
                },
            })
        })
        .await
        .map_err(|_| SourceError::LocalReadFailed)?
    }

    /// Open the root selected by the trusted native caller.
    pub fn open_root(path: &Path) -> Result<Dir, SourceError> {
        if !path.is_absolute() {
            return Err(SourceError::InvalidRequest);
        }
        Dir::open_ambient_dir(path, ambient_authority()).map_err(io_error)
    }
}

fn inspect(
    root: &Dir,
    path: &Path,
    budget: &mut u64,
    cancel: &CancellationToken,
) -> Result<Item, SourceError> {
    let components = path
        .components()
        .map(|part| match part {
            Component::Normal(value) => value
                .to_str()
                .filter(|name| archive::safe_component(name))
                .ok_or(SourceError::InvalidRequest),
            _ => Err(SourceError::InvalidRequest),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (filename, parents) = components.split_last().ok_or(SourceError::InvalidRequest)?;
    if parents.len() > 16 {
        return Err(SourceError::LocalLimitExceeded);
    }
    let mut dir = root.try_clone().map_err(io_error)?;
    for parent in parents {
        dir = dir.open_dir_nofollow(parent).map_err(io_error)?;
    }
    if !dir.symlink_metadata(filename).map_err(io_error)?.is_file() {
        return Err(SourceError::Forbidden);
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No).nonblock(true);
    let mut file = dir.open_with(filename, &options).map_err(io_error)?;
    let info = file.metadata().map_err(io_error)?;
    if !info.is_file() {
        return Err(SourceError::Forbidden);
    }
    let size = info.len();
    if size > archive::ARCHIVE_LIMIT || size > *budget {
        return Err(SourceError::LocalLimitExceeded);
    }
    // Use a bounded, coherent byte snapshot for hashing and parsing. This also
    // prevents concurrent writes from changing the bytes observed by the parser.
    let mut bytes = Vec::with_capacity(size as usize);
    let mut sha1 = sha1::Sha1::new();
    let mut sha512 = Sha512::new();
    let mut sha256 = sha2::Sha256::new();
    let mut read_total = 0;
    let mut chunk = [0; 32 * 1024];
    loop {
        check_cancel(cancel)?;
        let len = file.read(&mut chunk).map_err(io_error)?;
        if len == 0 {
            break;
        }
        read_total += len as u64;
        if read_total > size {
            return Err(SourceError::LocalReadFailed);
        }
        bytes.extend_from_slice(&chunk[..len]);
        sha1.update(&chunk[..len]);
        sha512.update(&chunk[..len]);
        sha256.update(&chunk[..len]);
    }
    if read_total != size {
        return Err(SourceError::LocalReadFailed);
    }
    *budget -= size;
    let after = file.metadata().map_err(io_error)?;
    if after.len() != size || after.modified().ok() != info.modified().ok() {
        return Err(SourceError::LocalReadFailed);
    }
    let archive = archive::inspect(&mut std::io::Cursor::new(bytes), cancel)?;
    let digest = hex::encode(sha256.finalize());
    metadata::normalize(
        archive,
        filename,
        size,
        digest,
        vec![
            FileHash {
                algorithm: HashAlgorithm::Sha1,
                digest: external(hex::encode(sha1.finalize()))?,
            },
            FileHash {
                algorithm: HashAlgorithm::Sha512,
                digest: external(hex::encode(sha512.finalize()))?,
            },
        ],
    )
}

fn external(value: String) -> Result<ExternalKey, SourceError> {
    value.try_into().map_err(|_| SourceError::InvalidResponse)
}

fn find<T>(value: Option<T>, cancel: &CancellationToken) -> Result<T, SourceError> {
    check_cancel(cancel)?;
    value.ok_or(SourceError::NotFound)
}

impl ContentProvider for LocalProvider {
    fn source(&self) -> Source {
        Source::Local
    }
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn search(
        &self,
        request: SearchRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            request.validate(self.source(), self.capabilities())?;
            if request.locale.is_some() {
                return Err(SourceError::Unsupported(Operation::Search));
            }
            let PageRequest::Offset { offset, limit } = request.page else {
                return Err(SourceError::InvalidRequest);
            };
            let query = request.query.map(|query| query.to_lowercase());
            let mut hits: Vec<_> = self
                .items
                .iter()
                .filter(|item| {
                    query
                        .as_ref()
                        .is_none_or(|query| item.project.title.to_lowercase().contains(query))
                        && request.kind.as_ref().is_none_or(|kind| {
                            item.project
                                .kinds
                                .as_ref()
                                .is_some_and(|kinds| kinds.contains(kind))
                        })
                        && request.loader.as_ref().is_none_or(|loader| {
                            item.version
                                .loaders
                                .as_ref()
                                .is_some_and(|loaders| loaders.contains(loader))
                        })
                        && request.game_version.as_ref().is_none_or(|version| {
                            item.version
                                .game_versions
                                .as_ref()
                                .is_some_and(|versions| versions.contains(version))
                        })
                })
                .collect();
            if request.sort == Sort::Title {
                hits.sort_by_cached_key(|item| {
                    let SourceId::Local(key) = &item.project.id.0 else {
                        unreachable!()
                    };
                    (item.project.title.to_lowercase(), key.as_str())
                });
            }
            let total = hits.len() as u64;
            let items = hits
                .into_iter()
                .skip(offset as usize)
                .take(limit.get() as usize)
                .map(|item| item.project.clone())
                .collect::<Vec<_>>();
            let next = u64::from(offset) + items.len() as u64;
            let continuation = if next < total {
                Continuation::Next {
                    page: PageRequest::Offset {
                        offset: next as u32,
                        limit,
                    },
                }
            } else {
                Continuation::End
            };
            Ok(Page {
                items,
                total: Some(total),
                continuation,
            })
        })
    }

    fn project(&self, id: ProjectId, cancel: CancellationToken) -> ProviderFuture<'_, Project> {
        Box::pin(async move {
            find(
                self.items
                    .iter()
                    .find(|item| item.project.id == id)
                    .map(|item| item.project.clone()),
                &cancel,
            )
        })
    }

    fn versions(
        &self,
        id: ProjectId,
        page: PageRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Version>> {
        Box::pin(async move {
            page.validate(Pagination::Unpaged, Operation::Versions)?;
            let version = find(
                self.items
                    .iter()
                    .find(|item| item.project.id == id)
                    .map(|item| item.version.clone()),
                &cancel,
            )?;
            Ok(Page {
                items: vec![version],
                total: Some(1),
                continuation: Continuation::End,
            })
        })
    }

    fn version_details<'a>(
        &'a self,
        id: VersionId,
        _scope: &'a mut VersionReadScope,
        cancel: CancellationToken,
    ) -> ProviderFuture<'a, VersionDetails> {
        Box::pin(async move {
            find(
                self.items
                    .iter()
                    .find(|item| item.version.id == id)
                    .map(|item| VersionDetails {
                        version: item.version.clone(),
                        files: vec![item.file.clone()],
                        dependencies: item.dependencies.clone(),
                    }),
                &cancel,
            )
        })
    }

    fn files(&self, id: VersionId, cancel: CancellationToken) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async move {
            find(
                self.items
                    .iter()
                    .find(|item| item.version.id == id)
                    .map(|item| vec![item.file.clone()]),
                &cancel,
            )
        })
    }

    fn dependencies(
        &self,
        id: VersionId,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<Dependency>> {
        Box::pin(async move {
            find(
                self.items
                    .iter()
                    .find(|item| item.version.id == id)
                    .map(|item| item.dependencies.clone()),
                &cancel,
            )
        })
    }

    fn categories(&self, _: CancellationToken) -> ProviderFuture<'_, Vec<Category>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Categories)) })
    }

    fn resolve_hash(
        &self,
        hash: FileHash,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async move {
            check_cancel(&cancel)?;
            let length = match hash.algorithm {
                HashAlgorithm::Sha1 => 40,
                HashAlgorithm::Sha512 => 128,
                _ => return Err(SourceError::Unsupported(Operation::ResolveHash)),
            };
            let digest = hash.digest.as_str();
            if digest.len() != length || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(SourceError::InvalidRequest);
            }
            Ok(self
                .items
                .iter()
                .filter(|item| {
                    item.file.hashes.as_ref().is_some_and(|hashes| {
                        hashes.iter().any(|value| {
                            value.algorithm == hash.algorithm
                                && value.digest.as_str().eq_ignore_ascii_case(digest)
                        })
                    })
                })
                .map(|item| item.file.clone())
                .collect())
        })
    }

    fn dependents(
        &self,
        _: ProjectId,
        _: PageRequest,
        _: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Dependents)) })
    }

    fn download_metadata(&self, id: FileId, cancel: CancellationToken) -> ProviderFuture<'_, File> {
        Box::pin(async move {
            find(
                self.items
                    .iter()
                    .find(|item| item.file.id == id)
                    .map(|item| item.file.clone()),
                &cancel,
            )
        })
    }
}
