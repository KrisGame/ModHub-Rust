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
pub const DEFAULT_PROFILE_SCAN_MAX_FILES: usize = 256;
pub const DEFAULT_PROFILE_SCAN_MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;

struct Item {
    project: Project,
    version: Version,
    file: File,
    dependencies: Vec<Dependency>,
    declared_mod_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalScanLimits {
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
}

impl Default for LocalScanLimits {
    fn default() -> Self {
        Self {
            max_files: DEFAULT_PROFILE_SCAN_MAX_FILES,
            max_file_bytes: archive::ARCHIVE_LIMIT,
            max_total_bytes: DEFAULT_PROFILE_SCAN_MAX_TOTAL_BYTES,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalScanLimitReason {
    MaxFiles,
    MaxTotalBytes,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalMetadataStatus {
    Parsed,
    NoDescriptor,
    CorruptArchive,
    UnsafeArchive,
    MetadataLimitExceeded,
}

#[derive(Clone, Debug)]
pub struct LocalFileInspection {
    pub relative_path: PathBuf,
    pub size_bytes: u64,
    pub sha256: String,
    pub sha1: String,
    pub sha512: String,
    pub modified_ns: Option<u128>,
    pub metadata_status: LocalMetadataStatus,
    pub project: Option<Project>,
    pub version: Option<Version>,
    pub file: Option<File>,
    pub dependencies: Vec<Dependency>,
    pub declared_mod_ids: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalFileFailureKind {
    ConcurrentModification,
    FileTooLarge,
    ReadFailed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalFileFailure {
    pub relative_path: PathBuf,
    pub kind: LocalFileFailureKind,
}

#[derive(Clone, Debug, Default)]
pub struct LocalScanOutcome {
    pub files: Vec<LocalFileInspection>,
    pub failures: Vec<LocalFileFailure>,
    pub truncated: bool,
    pub limit_reason: Option<LocalScanLimitReason>,
}

struct ReadFileBytes {
    filename: String,
    size: u64,
    bytes: Vec<u8>,
    sha256: String,
    sha1: String,
    sha512: String,
    modified_ns: Option<u128>,
}

static LOCAL_WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// Read-only snapshot of explicitly selected files. Rebuild to observe changes.
pub struct LocalProvider {
    items: Vec<Item>,
    capabilities: Capabilities,
}

impl LocalProvider {
    pub fn inspect_import(
        filename: &str,
        bytes: &[u8],
        cancel: &CancellationToken,
    ) -> Result<LocalFileInspection, SourceError> {
        if !archive::safe_component(filename) || filename.len() > 255 {
            return Err(SourceError::InvalidRequest);
        }
        if bytes.len() as u64 > archive::ARCHIVE_LIMIT {
            return Err(SourceError::LocalLimitExceeded);
        }
        let mut sha256 = sha2::Sha256::new();
        let mut sha1 = sha1::Sha1::new();
        let mut sha512 = Sha512::new();
        for chunk in bytes.chunks(32 * 1024) {
            check_cancel(cancel)?;
            sha256.update(chunk);
            sha1.update(chunk);
            sha512.update(chunk);
        }
        let archive = archive::inspect(&mut std::io::Cursor::new(bytes), cancel);
        finish_file_inspection(
            PathBuf::from(filename),
            ReadFileBytes {
                filename: filename.to_owned(),
                bytes: Vec::new(),
                size: bytes.len() as u64,
                sha256: hex::encode(sha256.finalize()),
                sha1: hex::encode(sha1.finalize()),
                sha512: hex::encode(sha512.finalize()),
                modified_ns: None,
            },
            archive,
        )
    }

    /// The caller supplies a trusted, already authorized root. Every component
    /// below it is opened relative to a directory handle with no link following.
    pub async fn index(
        root: Dir,
        files: Vec<PathBuf>,
        cancel: CancellationToken,
    ) -> Result<Self, SourceError> {
        if files.len() > MAX_FILES {
            return Err(SourceError::LocalLimitExceeded);
        }
        let permit = with_cancellation(&cancel, async {
            LOCAL_WORKERS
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

    /// Bounded, cancelable, per-file inspection reusing the exact LocalProvider
    /// no-follow file reader, hashing, and archive metadata parser. Does NOT
    /// deduplicate distinct paths that happen to share identical bytes.
    pub async fn inspect_files(
        root: Dir,
        files: Vec<PathBuf>,
        limits: LocalScanLimits,
        cancel: CancellationToken,
    ) -> Result<LocalScanOutcome, SourceError> {
        let permit = with_cancellation(&cancel, async {
            LOCAL_WORKERS
                .acquire()
                .await
                .map_err(|_| SourceError::LocalReadFailed)
        })
        .await?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut outcome = LocalScanOutcome::default();
            let mut budget = limits.max_total_bytes;
            let max_file_bytes = limits.max_file_bytes.min(archive::ARCHIVE_LIMIT);

            for path in files {
                check_cancel(&cancel)?;
                if outcome.files.len().saturating_add(outcome.failures.len()) >= limits.max_files {
                    outcome.truncated = true;
                    outcome.limit_reason = Some(LocalScanLimitReason::MaxFiles);
                    break;
                }
                match read_file_no_follow(&root, &path, max_file_bytes, &mut budget, &cancel) {
                    Ok(read) => {
                        let inspection = build_file_inspection(path, read, &cancel)?;
                        outcome.files.push(inspection);
                    }
                    Err(ReadFileError::Cancelled) => return Err(SourceError::Cancelled),
                    Err(ReadFileError::Security(err)) => return Err(err),
                    Err(ReadFileError::BatchBudgetExhausted) => {
                        outcome.truncated = true;
                        outcome.limit_reason = Some(LocalScanLimitReason::MaxTotalBytes);
                        break;
                    }
                    Err(ReadFileError::FileTooLarge) => {
                        outcome.failures.push(LocalFileFailure {
                            relative_path: path,
                            kind: LocalFileFailureKind::FileTooLarge,
                        });
                    }
                    Err(ReadFileError::ConcurrentModification) | Err(ReadFileError::NotFound) => {
                        outcome.failures.push(LocalFileFailure {
                            relative_path: path,
                            kind: LocalFileFailureKind::ConcurrentModification,
                        });
                    }
                    Err(ReadFileError::ReadFailed) => {
                        outcome.failures.push(LocalFileFailure {
                            relative_path: path,
                            kind: LocalFileFailureKind::ReadFailed,
                        });
                    }
                }
            }
            check_cancel(&cancel)?;
            Ok(outcome)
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

enum ReadFileError {
    Cancelled,
    NotFound,
    Security(SourceError),
    BatchBudgetExhausted,
    FileTooLarge,
    ConcurrentModification,
    ReadFailed,
}

fn read_file_no_follow(
    root: &Dir,
    path: &Path,
    max_file_bytes: u64,
    budget: &mut u64,
    cancel: &CancellationToken,
) -> Result<ReadFileBytes, ReadFileError> {
    let components = path
        .components()
        .map(|part| match part {
            Component::Normal(value) => value
                .to_str()
                .filter(|name| archive::safe_component(name))
                .ok_or(ReadFileError::Security(SourceError::InvalidRequest)),
            _ => Err(ReadFileError::Security(SourceError::InvalidRequest)),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (filename, parents) = components
        .split_last()
        .ok_or(ReadFileError::Security(SourceError::InvalidRequest))?;
    if parents.len() > 16 {
        return Err(ReadFileError::Security(SourceError::LocalLimitExceeded));
    }
    let mut dir = root.try_clone().map_err(|e| map_open_error(e, false))?;
    for parent in parents {
        dir = dir
            .open_dir_nofollow(parent)
            .map_err(|e| map_open_error(e, true))?;
    }
    let sym_meta = dir
        .symlink_metadata(filename)
        .map_err(|e| map_open_error(e, false))?;
    if !sym_meta.is_file() {
        return Err(ReadFileError::Security(SourceError::Forbidden));
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No).nonblock(true);
    let mut file = dir
        .open_with(filename, &options)
        .map_err(|e| map_open_error(e, true))?;
    let info = file.metadata().map_err(|_| ReadFileError::ReadFailed)?;
    if !info.is_file() {
        return Err(ReadFileError::Security(SourceError::Forbidden));
    }
    let size = info.len();
    if size > max_file_bytes {
        return Err(ReadFileError::FileTooLarge);
    }
    if size > *budget {
        return Err(ReadFileError::BatchBudgetExhausted);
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
        if cancel.is_cancelled() {
            return Err(ReadFileError::Cancelled);
        }
        let len = file
            .read(&mut chunk)
            .map_err(|_| ReadFileError::ReadFailed)?;
        if len == 0 {
            break;
        }
        read_total += len as u64;
        if read_total > size {
            return Err(ReadFileError::ConcurrentModification);
        }
        bytes.extend_from_slice(&chunk[..len]);
        sha1.update(&chunk[..len]);
        sha512.update(&chunk[..len]);
        sha256.update(&chunk[..len]);
    }
    if read_total != size {
        return Err(ReadFileError::ConcurrentModification);
    }
    let after = file.metadata().map_err(|_| ReadFileError::ReadFailed)?;
    if after.len() != size || after.modified().ok() != info.modified().ok() {
        return Err(ReadFileError::ConcurrentModification);
    }
    *budget -= size;
    let modified_ns = info.modified().ok().and_then(|ts| {
        ts.into_std()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_nanos())
    });
    Ok(ReadFileBytes {
        filename: (*filename).to_owned(),
        size,
        bytes,
        sha256: hex::encode(sha256.finalize()),
        sha1: hex::encode(sha1.finalize()),
        sha512: hex::encode(sha512.finalize()),
        modified_ns,
    })
}

fn map_open_error(error: std::io::Error, treat_denied_as_security: bool) -> ReadFileError {
    match error.kind() {
        std::io::ErrorKind::NotFound => ReadFileError::NotFound,
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::InvalidInput
            if treat_denied_as_security =>
        {
            ReadFileError::Security(SourceError::Forbidden)
        }
        std::io::ErrorKind::PermissionDenied => ReadFileError::Security(SourceError::Forbidden),
        _ => ReadFileError::ReadFailed,
    }
}

fn build_file_inspection(
    relative_path: PathBuf,
    read: ReadFileBytes,
    cancel: &CancellationToken,
) -> Result<LocalFileInspection, SourceError> {
    let archive_result = archive::inspect(&mut std::io::Cursor::new(&read.bytes), cancel);
    finish_file_inspection(relative_path, read, archive_result)
}

fn finish_file_inspection(
    relative_path: PathBuf,
    read: ReadFileBytes,
    archive_result: Result<archive::Archive, SourceError>,
) -> Result<LocalFileInspection, SourceError> {
    let archive = match archive_result {
        Ok(archive) => archive,
        Err(SourceError::Cancelled) => return Err(SourceError::Cancelled),
        Err(SourceError::UnsafeArchive) => {
            return Ok(LocalFileInspection {
                relative_path,
                size_bytes: read.size,
                sha256: read.sha256,
                sha1: read.sha1,
                sha512: read.sha512,
                modified_ns: read.modified_ns,
                metadata_status: LocalMetadataStatus::UnsafeArchive,
                project: None,
                version: None,
                file: None,
                dependencies: Vec::new(),
                declared_mod_ids: Vec::new(),
            });
        }
        Err(SourceError::LocalLimitExceeded) => {
            return Ok(LocalFileInspection {
                relative_path,
                size_bytes: read.size,
                sha256: read.sha256,
                sha1: read.sha1,
                sha512: read.sha512,
                modified_ns: read.modified_ns,
                metadata_status: LocalMetadataStatus::MetadataLimitExceeded,
                project: None,
                version: None,
                file: None,
                dependencies: Vec::new(),
                declared_mod_ids: Vec::new(),
            });
        }
        Err(_) => {
            return Ok(LocalFileInspection {
                relative_path,
                size_bytes: read.size,
                sha256: read.sha256,
                sha1: read.sha1,
                sha512: read.sha512,
                modified_ns: read.modified_ns,
                metadata_status: LocalMetadataStatus::CorruptArchive,
                project: None,
                version: None,
                file: None,
                dependencies: Vec::new(),
                declared_mod_ids: Vec::new(),
            });
        }
    };

    let has_descriptor = !archive.descriptors.is_empty()
        || archive.resource_pack
        || archive.data_pack
        || archive.shaders;
    let hashes = vec![
        FileHash {
            algorithm: HashAlgorithm::Sha1,
            digest: external(read.sha1.clone())?,
        },
        FileHash {
            algorithm: HashAlgorithm::Sha512,
            digest: external(read.sha512.clone())?,
        },
    ];
    match metadata::normalize(
        archive,
        &read.filename,
        read.size,
        read.sha256.clone(),
        hashes,
    ) {
        Ok(item) => Ok(LocalFileInspection {
            relative_path,
            size_bytes: read.size,
            sha256: read.sha256,
            sha1: read.sha1,
            sha512: read.sha512,
            modified_ns: read.modified_ns,
            metadata_status: if has_descriptor {
                LocalMetadataStatus::Parsed
            } else {
                LocalMetadataStatus::NoDescriptor
            },
            project: Some(item.project),
            version: Some(item.version),
            file: Some(item.file),
            dependencies: item.dependencies,
            declared_mod_ids: item.declared_mod_ids,
        }),
        Err(SourceError::Cancelled) => Err(SourceError::Cancelled),
        Err(_) => Ok(LocalFileInspection {
            relative_path,
            size_bytes: read.size,
            sha256: read.sha256,
            sha1: read.sha1,
            sha512: read.sha512,
            modified_ns: read.modified_ns,
            metadata_status: LocalMetadataStatus::CorruptArchive,
            project: None,
            version: None,
            file: None,
            dependencies: Vec::new(),
            declared_mod_ids: Vec::new(),
        }),
    }
}

fn inspect(
    root: &Dir,
    path: &Path,
    budget: &mut u64,
    cancel: &CancellationToken,
) -> Result<Item, SourceError> {
    let read =
        read_file_no_follow(root, path, archive::ARCHIVE_LIMIT, budget, cancel).map_err(|err| {
            match err {
                ReadFileError::Cancelled => SourceError::Cancelled,
                ReadFileError::NotFound => SourceError::NotFound,
                ReadFileError::Security(source) => source,
                ReadFileError::BatchBudgetExhausted | ReadFileError::FileTooLarge => {
                    SourceError::LocalLimitExceeded
                }
                ReadFileError::ConcurrentModification | ReadFileError::ReadFailed => {
                    SourceError::LocalReadFailed
                }
            }
        })?;
    let archive = archive::inspect(&mut std::io::Cursor::new(read.bytes), cancel)?;
    metadata::normalize(
        archive,
        &read.filename,
        read.size,
        read.sha256,
        vec![
            FileHash {
                algorithm: HashAlgorithm::Sha1,
                digest: external(read.sha1)?,
            },
            FileHash {
                algorithm: HashAlgorithm::Sha512,
                digest: external(read.sha512)?,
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
