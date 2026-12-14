use super::*;
use crate::{app_paths::install::check_zip_entries, downloads_manager::DownloadManager};
use modhub::{
    dependencies::compatibility::{Environment, artifact},
    downloads::{
        DownloadKind, DownloadPool, DownloadRequest, DownloadSource, DownloadState, ExpectedHashes,
        IntegrityLevel,
    },
    providers::{
        DownloadAccess, File,
        local::{LocalFileInspection, LocalProvider},
    },
};
use std::collections::BTreeMap;
use std::io::{Read, Seek};

const OP: &str = "preflight_artifact";
const MAX_BYTES: u64 = 128 * 1024 * 1024;
fn error(code: ErrorCode) -> AppError {
    AppError::new(code, OP)
}

async fn inspect(
    dm: &DownloadManager,
    project: &ProjectId,
    file: &File,
    env: &Environment,
    cancel: &CancellationToken,
    progress: &(dyn Fn(&'static str) + Sync),
) -> Result<Vec<LocalFileInspection>, AppError> {
    if cancel.is_cancelled() {
        return Err(error(ErrorCode::ProviderCancelled));
    }
    let hashes = ExpectedHashes::from_provider_hashes(file.hashes.as_deref().unwrap_or_default())?;
    if !matches!(file.download, DownloadAccess::Direct { .. })
        || (hashes.sha512.is_none() && hashes.sha256.is_none())
        || !matches!(file.size_bytes, Some(1..=MAX_BYTES))
    {
        return Err(error(ErrorCode::FileRestricted));
    }
    progress("downloading");
    let queued = dm
        .enqueue_pinned(DownloadRequest {
            parent_job_id: None,
            kind: DownloadKind::Mod,
            pool: Some(DownloadPool::Artifact),
            priority: 20,
            source: DownloadSource::from(project.0.source()),
            project_id: Some(project.clone()),
            version_id: Some(file.id.version.clone()),
            file_id: Some(file.id.clone()),
            filename: file.filename.clone(),
            expected_size: file.size_bytes,
            expected_hashes: hashes.clone(),
            access: file.download.clone(),
        })
        .await?;
    let id = queued.item.id;
    let item = if let Some(waiter) = queued.waiter_id {
        match cancel
            .run_until_cancelled(dm.wait_for_download(id, waiter))
            .await
        {
            Some(result) => result?,
            None => {
                dm.cancel_pinned_waiter_and_unpin(id, waiter).await;
                return Err(error(ErrorCode::ProviderCancelled));
            }
        }
    } else {
        queued.item
    };
    if item.state != DownloadState::Completed {
        return Err(error(if item.state == DownloadState::Cancelled {
            ErrorCode::ProviderCancelled
        } else {
            item.failure
                .map_or(ErrorCode::DownloadStorageFailed, |e| e.code)
        }));
    }
    let sha = item
        .artifact_sha256
        .ok_or_else(|| error(ErrorCode::HashMismatch))?;
    let result = async {
        if item.integrity_level != IntegrityLevel::VerifiedExpectedHash {
            return Err(error(ErrorCode::HashMismatch));
        }
        progress("analyzing");
        let mut handle = dm
            .read_verified_cached_artifact(&sha, &hashes, file.size_bytes)
            .await?
            .ok_or_else(|| error(ErrorCode::HashMismatch))?;
        let token = cancel.clone();
        let env = env.clone();
        let name = file.filename.clone();
        let expected = sha.clone();
        let size = file.size_bytes;
        tauri::async_runtime::spawn_blocking(move || {
            let mut bytes = Vec::new();
            handle
                .rewind()
                .and_then(|_| handle.take(MAX_BYTES + 1).read_to_end(&mut bytes))
                .map_err(|_| error(ErrorCode::LocalReadFailed))?;
            if size != Some(bytes.len() as u64) {
                return Err(error(ErrorCode::HashMismatch));
            }
            let data = verified(&name, &bytes, &token, &expected, &hashes)?;
            ArchiveScan::read(data, &bytes, &token, &env)
        })
        .await
        .map_err(|_| error(ErrorCode::LocalReadFailed))?
    }
    .await;
    dm.set_cache_pin(&sha, -1).await?;
    result
}

fn verified(
    name: &str,
    bytes: &[u8],
    token: &CancellationToken,
    expected: &str,
    hashes: &ExpectedHashes,
) -> Result<LocalFileInspection, AppError> {
    let data = LocalProvider::inspect_import(name, bytes, token)?;
    if data.sha256 != expected || !hashes.matches_actual(&data.sha256, &data.sha1, &data.sha512) {
        return Err(error(ErrorCode::HashMismatch));
    }
    Ok(data)
}
struct ArchiveScan<'a> {
    env: &'a Environment,
    cancel: &'a CancellationToken,
    out: Vec<LocalFileInspection>,
    remaining: u64,
    dependencies: usize,
    metadata_bytes: usize,
}
impl<'a> ArchiveScan<'a> {
    fn read(
        data: LocalFileInspection,
        bytes: &[u8],
        cancel: &'a CancellationToken,
        env: &'a Environment,
    ) -> Result<Vec<LocalFileInspection>, AppError> {
        let mut scan = Self {
            env,
            cancel,
            out: vec![],
            remaining: MAX_BYTES,
            dependencies: 0,
            metadata_bytes: 0,
        };
        scan.inspect_tree(data, bytes, 0)?;
        Ok(scan.out)
    }
    fn inspect_tree(
        &mut self,
        data: LocalFileInspection,
        bytes: &[u8],
        depth: usize,
    ) -> Result<(), AppError> {
        let cancel = self.cancel;
        let limit = || error(ErrorCode::LocalLimitExceeded);
        let invalid = || error(ErrorCode::UnsafeArchive);
        self.dependencies += data.dependencies.len();
        if let Some(project) = &data.project {
            self.metadata_bytes += serde_json::to_vec(&project.provenance.source_metadata)
                .map_err(|_| invalid())?
                .len();
        }
        if depth > 3
            || self.out.len() >= 128
            || self.dependencies > 2048
            || self.metadata_bytes > 2 * 1024 * 1024
        {
            return Err(limit());
        }
        let mut nested = BTreeMap::new();
        if let Some(side) = self.env.side
            && let Some(list) = artifact::nested_jars(&data, &self.env.loader, side)
        {
            let fabric = self.env.loader == Loader::Fabric;
            for entry in list.as_array().ok_or_else(invalid)? {
                let name = if fabric { &entry["file"] } else { entry };
                let name = name
                    .as_str()
                    .filter(|s| s.ends_with(".jar"))
                    .ok_or_else(invalid)?;
                if nested.insert(name.to_string(), Vec::new()).is_some() || nested.len() > 128 {
                    return Err(limit());
                }
            }
        }
        if !bytes.starts_with(b"PK") {
            return Err(invalid());
        }
        check_zip_entries(
            &mut std::io::Cursor::new(bytes),
            bytes.len() as u64,
            &Default::default(),
            Some(cancel),
            |path, chunk| {
                self.remaining = self
                    .remaining
                    .checked_sub(chunk.len() as u64)
                    .ok_or_else(limit)?;
                if let Some(buf) = nested.get_mut(path) {
                    buf.extend_from_slice(chunk);
                }
                Ok(())
            },
        )?;
        self.out.push(data);
        for (name, child) in nested {
            let item = LocalProvider::inspect_import(
                name.rsplit('/').next().ok_or_else(invalid)?,
                &child,
                cancel,
            )?;
            self.inspect_tree(item, &child, depth + 1)?;
        }
        Ok(())
    }
}

pub(crate) struct Preflight {
    pub manager: DownloadManager,
    pub progress: Arc<dyn Fn(&'static str) + Send + Sync>,
}

fn targets(
    plan: &InstallPlan,
    kinds: &BTreeMap<ProjectId, ContentKind>,
) -> impl Iterator<Item = (ProjectId, File)> {
    plan.actions().iter().filter_map(|action| {
        if !matches!(
            action.kind,
            ReconciledActionKind::Install
                | ReconciledActionKind::Upgrade { .. }
                | ReconciledActionKind::Downgrade { .. }
                | ReconciledActionKind::Replace { .. }
        ) {
            return None;
        }
        let selection = action.target.as_ref()?;
        let file = action.target_file.as_ref()?;
        (kinds.get(&selection.project) == Some(&ContentKind::Mod)
            && selection.file.as_ref() == Some(&file.id)
            && matches!(file.download, DownloadAccess::Direct { .. }))
        .then(|| (selection.project.clone(), file.clone()))
    })
}

pub(super) struct Checked(Vec<(ProjectId, File)>);
impl Checked {
    pub(super) fn verify(
        &self,
        plan: &InstallPlan,
        kinds: &BTreeMap<ProjectId, ContentKind>,
    ) -> Result<(), AppError> {
        let current: Vec<_> = targets(plan, kinds).collect();
        if self.0.len() != current.len()
            || !self
                .0
                .iter()
                .all(|(p, f)| current.iter().any(|(q, g)| p == q && same_file(f, g)))
        {
            return Err(error(ErrorCode::PlanStale));
        }
        Ok(())
    }
}
fn same_file(f: &File, g: &File) -> bool {
    f.id == g.id && f.filename == g.filename && f.size_bytes == g.size_bytes && f.hashes == g.hashes
}
impl Preflight {
    pub(super) async fn enrich(
        &self,
        input: &mut ValidatedPreviewRequest,
        plan: &InstallPlan,
        kinds: &BTreeMap<ProjectId, ContentKind>,
        cancel: &CancellationToken,
    ) -> Result<Checked, AppError> {
        let files: Vec<_> = targets(plan, kinds).collect();
        if files.len() > MAX_ROOTS
            || files
                .iter()
                .map(|(_, f)| f.size_bytes.unwrap_or_default())
                .fold(0u64, u64::saturating_add)
                > 2 * MAX_BYTES
        {
            return Err(error(ErrorCode::LocalLimitExceeded));
        }
        for (project, file) in &files {
            let items = inspect(
                &self.manager,
                project,
                file,
                plan.environment(),
                cancel,
                self.progress.as_ref(),
            )
            .await?;
            let env = plan.environment();
            if let Some(side) = env.side
                && let Some(mut evidence) = artifact::from_inspections(&items, &env.loader, side)
            {
                input
                    .metadata
                    .entry(Subject::File(file.id.clone()))
                    .or_default()
                    .push(evidence.clone());
                evidence.artifact = None;
                evidence.mod_ids = None;
                input
                    .metadata
                    .entry(Subject::Version(file.id.version.clone()))
                    .or_default()
                    .push(evidence);
            }
        }
        (self.progress)("resolving");
        Ok(Checked(files))
    }
}

#[cfg(test)]
mod tests;
