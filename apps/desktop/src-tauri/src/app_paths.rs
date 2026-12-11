use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir as CapDir, OpenOptions as CapOpenOptions},
};
use modhub::downloads::DownloadId;
use modhub::lockfile::{MAX_LOCKFILE_BYTES, is_safe_path_component};
use modhub::profiles::ProfileId;
use modhub::providers::ContentKind;
use sha2::{Digest, Sha256};
use tauri::{Manager, Runtime};
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, ErrorCode};

pub(crate) mod backups;
pub(crate) mod install;
pub(crate) mod worlds;

const PROFILE_GAME_SUBDIRS: [&str; 6] = [
    "mods",
    "resourcepacks",
    "shaderpacks",
    "saves",
    "config",
    "screenshots",
];

const CLONE_ALLOWED_SUBDIRS: [&str; 3] = ["saves", "config", "screenshots"];
const MAX_CLONE_ENTRIES: usize = 4_096;
const MAX_CLONE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_CLONE_DEPTH: usize = 32;
const MAX_DELETE_DEPTH: usize = 64;

#[derive(Clone)]
pub(crate) struct AppPaths {
    root: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct ProfileDirs {
    pub(crate) root: PathBuf,
    pub(crate) game: PathBuf,
    #[allow(dead_code)]
    pub(crate) meta: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ContentEnumLimits {
    pub(crate) max_worlds: usize,
    pub(crate) max_dir_entries: usize,
    pub(crate) max_total_entries: usize,
}

impl Default for ContentEnumLimits {
    fn default() -> Self {
        Self {
            max_worlds: 64,
            max_dir_entries: 1_024,
            max_total_entries: 2_048,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DiscoveredContentFile {
    pub(crate) relative_path: String,
    pub(crate) kind: ContentKind,
    pub(crate) size_bytes: u64,
    pub(crate) modified_ns: Option<u128>,
}

#[derive(Clone, Debug)]
pub(crate) struct ContentEnumResult {
    pub(crate) files: Vec<DiscoveredContentFile>,
    pub(crate) truncated: bool,
    pub(crate) limit_reason: Option<&'static str>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum LockfileReadBytes {
    Missing,
    TooLarge,
    ConcurrentChange,
    Loaded {
        bytes: Vec<u8>,
        size_bytes: u64,
        modified_ns: Option<u128>,
        sha256: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LockfileQuickStat {
    pub(crate) exists: bool,
    pub(crate) size_bytes: Option<u64>,
    pub(crate) modified_ns: Option<u128>,
    pub(crate) sha256: Option<String>,
}

impl AppPaths {
    pub(crate) fn resolve<R: Runtime>(app: &impl Manager<R>) -> Result<Self, AppError> {
        let root = app
            .path()
            .app_local_data_dir()
            .map_err(|_| AppError::storage(ErrorCode::PathInvalid))?;
        Self::from_root(&root)
    }

    pub(crate) fn from_root(root: &Path) -> Result<Self, AppError> {
        if !root.is_absolute() {
            return Err(AppError::storage(ErrorCode::PathInvalid));
        }
        Ok(Self {
            root: root.to_owned(),
        })
    }

    pub(crate) fn prepare_database(&self) -> Result<PathBuf, AppError> {
        self.prepare()
            .map_err(|_| AppError::storage(ErrorCode::PathInvalid))
    }

    pub(crate) fn prepare_profile_dirs(&self, id: ProfileId) -> Result<ProfileDirs, AppError> {
        self.prepare_profile_dirs_io(id).map_err(|_| {
            let _ = self.remove_profile_dir_io(id);
            AppError::new(ErrorCode::PathInvalid, "profile_prepare_dirs")
        })
    }

    pub(crate) fn verify_profile_dir(&self, id: ProfileId) -> Result<ProfileDirs, AppError> {
        self.verify_profile_dir_io(id)
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, "profile_verify_dir"))
    }

    /// Copies one or more whitelisted subdirectories (`saves`, `config`,
    /// `screenshots`) under a single shared entry/byte budget without following
    /// symlinks, junctions, or reparse points.
    pub(crate) fn copy_profile_subtrees(
        &self,
        source: ProfileId,
        target: ProfileId,
        subdirs: &[&str],
    ) -> Result<(), AppError> {
        if source == target
            || subdirs
                .iter()
                .any(|dir| !CLONE_ALLOWED_SUBDIRS.contains(dir))
        {
            return Err(AppError::invalid_request("clone_profile"));
        }
        self.copy_profile_subtrees_io(source, target, subdirs)
            .map_err(|error| {
                let code = if error.kind() == io::ErrorKind::InvalidInput
                    || error.kind() == io::ErrorKind::PermissionDenied
                {
                    ErrorCode::PathInvalid
                } else {
                    ErrorCode::ProfileStorageFailed
                };
                AppError::new(code, "clone_profile")
            })
    }

    pub(crate) fn remove_profile_dir(&self, id: ProfileId) -> Result<(), AppError> {
        self.remove_profile_dir_io(id).map_err(|error| {
            let code = if error.kind() == io::ErrorKind::InvalidInput {
                ErrorCode::PathInvalid
            } else {
                ErrorCode::ProfileStorageFailed
            };
            AppError::new(code, "delete_profile")
        })
    }

    /// Opens `profiles/<uuid>` step-by-step from the verified canonical app root
    /// using `cap_std::fs::Dir::open_dir_nofollow` (defense-in-depth against path TOCTOU).
    pub(crate) fn open_verified_profile_game_dir(&self, id: ProfileId) -> Result<CapDir, AppError> {
        let profile_dir = self.open_verified_profile_root_dir(id, "scan_profile_snapshot")?;
        profile_dir
            .open_dir_nofollow("game")
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, "scan_profile_snapshot"))
    }

    fn open_verified_profile_root_dir(
        &self,
        id: ProfileId,
        op: &'static str,
    ) -> Result<CapDir, AppError> {
        let canonical_root = self
            .canonical_root_io(false)
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, op))?;
        self.verify_profile_dir(id)?;
        let root_dir = CapDir::open_ambient_dir(&canonical_root, ambient_authority())
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, op))?;
        let profiles_dir = root_dir
            .open_dir_nofollow("profiles")
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, op))?;
        profiles_dir
            .open_dir_nofollow(id.as_hyphenated())
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, op))
    }

    /// Reads `profiles/<uuid>/lockfile.json` with strict step-by-step no-follow
    /// directory handles, reparse-point validation, bounded size limit, and
    /// pre/post modification detection.
    pub(crate) fn read_profile_lockfile_bytes(
        &self,
        id: ProfileId,
    ) -> Result<LockfileReadBytes, AppError> {
        let dirs = self.verify_profile_dir(id)?;
        let path = dirs.root.join("lockfile.json");
        let sym_meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(LockfileReadBytes::Missing);
            }
            Err(_) => {
                return Err(AppError::new(
                    ErrorCode::LocalReadFailed,
                    "read_profile_lockfile",
                ));
            }
        };
        if !sym_meta.is_file() || redirects(&sym_meta) {
            return Err(AppError::new(
                ErrorCode::PathInvalid,
                "read_profile_lockfile",
            ));
        }
        let profile_dir = self.open_verified_profile_root_dir(id, "read_profile_lockfile")?;
        let mut cap_opts = CapOpenOptions::new();
        cap_opts.read(true).follow(FollowSymlinks::No);
        let mut file = profile_dir
            .open_with("lockfile.json", &cap_opts)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    AppError::new(ErrorCode::LocalReadFailed, "read_profile_lockfile")
                } else if error.kind() == io::ErrorKind::InvalidInput
                    || error.kind() == io::ErrorKind::PermissionDenied
                {
                    AppError::new(ErrorCode::PathInvalid, "read_profile_lockfile")
                } else {
                    AppError::new(ErrorCode::LocalReadFailed, "read_profile_lockfile")
                }
            })?;
        let before = file
            .metadata()
            .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, "read_profile_lockfile"))?;
        if !before.is_file() {
            return Err(AppError::new(
                ErrorCode::PathInvalid,
                "read_profile_lockfile",
            ));
        }
        let expected_len = before.len();
        if expected_len > MAX_LOCKFILE_BYTES {
            return Ok(LockfileReadBytes::TooLarge);
        }
        let mut bytes = Vec::with_capacity(expected_len as usize);
        let read_len = file
            .by_ref()
            .take(MAX_LOCKFILE_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, "read_profile_lockfile"))?
            as u64;
        if read_len > MAX_LOCKFILE_BYTES {
            return Ok(LockfileReadBytes::TooLarge);
        }
        let after = file
            .metadata()
            .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, "read_profile_lockfile"))?;
        if read_len != expected_len
            || after.len() != expected_len
            || after.modified().ok() != before.modified().ok()
        {
            return Ok(LockfileReadBytes::ConcurrentChange);
        }
        let sha256 = hex::encode(Sha256::digest(&bytes));
        let modified_ns = before.modified().ok().and_then(|ts| {
            ts.into_std()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_nanos())
        });
        Ok(LockfileReadBytes::Loaded {
            bytes,
            size_bytes: expected_len,
            modified_ns,
            sha256,
        })
    }

    pub(crate) fn stat_profile_lockfile(
        &self,
        id: ProfileId,
    ) -> Result<LockfileQuickStat, AppError> {
        match self.read_profile_lockfile_bytes(id)? {
            LockfileReadBytes::Missing => Ok(LockfileQuickStat {
                exists: false,
                size_bytes: None,
                modified_ns: None,
                sha256: None,
            }),
            LockfileReadBytes::Loaded {
                size_bytes,
                modified_ns,
                sha256,
                ..
            } => Ok(LockfileQuickStat {
                exists: true,
                size_bytes: Some(size_bytes),
                modified_ns,
                sha256: Some(sha256),
            }),
            LockfileReadBytes::TooLarge | LockfileReadBytes::ConcurrentChange => {
                Ok(LockfileQuickStat {
                    exists: true,
                    size_bytes: None,
                    modified_ns: None,
                    sha256: None,
                })
            }
        }
    }

    /// Enumerates content files across `mods/`, `resourcepacks/`, `shaderpacks/`,
    /// and `saves/<world>/datapacks/` inside a verified isolated profile directory
    /// without following symlinks, junctions, or reparse points.
    pub(crate) fn enumerate_profile_content(
        &self,
        id: ProfileId,
        limits: ContentEnumLimits,
        cancel: &CancellationToken,
    ) -> Result<ContentEnumResult, AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::new(
                ErrorCode::ProviderCancelled,
                "scan_profile_snapshot",
            ));
        }
        let dirs = self.verify_profile_dir(id)?;
        let mut files = Vec::new();
        let mut truncated = false;
        let mut limit_reason = None;
        let mut global_limit_hit = false;

        for (subdir, kind) in [
            ("mods", ContentKind::Mod),
            ("resourcepacks", ContentKind::ResourcePack),
            ("shaderpacks", ContentKind::ShaderPack),
        ] {
            if cancel.is_cancelled() {
                return Err(AppError::new(
                    ErrorCode::ProviderCancelled,
                    "scan_profile_snapshot",
                ));
            }
            let dir_path = match verify_real_dir(&dirs.game, subdir) {
                Ok(path) => path,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(map_scan_io_error(error)),
            };
            scan_flat_content_dir(
                &dir_path,
                subdir,
                &kind,
                limits,
                cancel,
                &mut files,
                &mut truncated,
                &mut global_limit_hit,
                &mut limit_reason,
            )?;
            if global_limit_hit {
                break;
            }
        }

        if !global_limit_hit {
            match verify_real_dir(&dirs.game, "saves") {
                Ok(saves_dir) => {
                    scan_saves_datapacks(
                        &saves_dir,
                        limits,
                        cancel,
                        &mut files,
                        &mut truncated,
                        &mut global_limit_hit,
                        &mut limit_reason,
                    )?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(map_scan_io_error(error)),
            }
        }

        files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok(ContentEnumResult {
            files,
            truncated,
            limit_reason,
        })
    }

    fn canonical_root_io(&self, create: bool) -> io::Result<PathBuf> {
        if create {
            fs::create_dir_all(&self.root)?;
        }
        let info = self.root.symlink_metadata()?;
        if !info.is_dir() || redirects(&info) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid application root directory or reparse point",
            ));
        }
        self.root.canonicalize()
    }

    fn prepare(&self) -> io::Result<PathBuf> {
        let canonical_root = self.canonical_root_io(true)?;
        let data = ensure_real_dir(&canonical_root, "data")?;
        for name in [
            "modhub.db",
            "modhub.db-journal",
            "modhub.db-wal",
            "modhub.db-shm",
        ] {
            match data.join(name).symlink_metadata() {
                Ok(info) if info.is_file() && !redirects(&info) => {}
                Ok(_) => return Err(io::Error::other("invalid application database file")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(data.join("modhub.db"))
    }

    fn profiles_root_io(&self, create: bool) -> io::Result<PathBuf> {
        let canonical_root = self.canonical_root_io(create)?;
        if create {
            ensure_real_dir(&canonical_root, "profiles")
        } else {
            verify_real_dir(&canonical_root, "profiles")
        }
    }

    fn prepare_profile_dirs_io(&self, id: ProfileId) -> io::Result<ProfileDirs> {
        let profiles_root = self.profiles_root_io(true)?;
        let dir_name = id.as_hyphenated();
        let profile_root = ensure_real_dir(&profiles_root, &dir_name)?;
        let game = ensure_real_dir(&profile_root, "game")?;
        for sub in PROFILE_GAME_SUBDIRS {
            ensure_real_dir(&game, sub)?;
        }
        let meta = ensure_real_dir(&profile_root, "meta")?;
        Ok(ProfileDirs {
            root: profile_root,
            game,
            meta,
        })
    }

    fn verify_profile_dir_io(&self, id: ProfileId) -> io::Result<ProfileDirs> {
        let profiles_root = self.profiles_root_io(false)?;
        let dir_name = id.as_hyphenated();
        let profile_root = verify_real_dir(&profiles_root, &dir_name)?;
        let game = verify_real_dir(&profile_root, "game")?;
        let meta = verify_real_dir(&profile_root, "meta")?;
        Ok(ProfileDirs {
            root: profile_root,
            game,
            meta,
        })
    }

    fn copy_profile_subtrees_io(
        &self,
        source: ProfileId,
        target: ProfileId,
        subdirs: &[&str],
    ) -> io::Result<()> {
        let src_dirs = self.verify_profile_dir_io(source)?;
        let dst_dirs = self.verify_profile_dir_io(target)?;
        let mut budget = CopyBudget {
            entries: 0,
            bytes: 0,
        };
        for &subdir in subdirs {
            let src_sub = match verify_real_dir(&src_dirs.game, subdir) {
                Ok(dir) => dir,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let dst_sub = ensure_real_dir(&dst_dirs.game, subdir)?;
            copy_dir_no_follow(&src_sub, &dst_sub, 0, &mut budget)?;
        }
        Ok(())
    }

    fn remove_profile_dir_io(&self, id: ProfileId) -> io::Result<()> {
        let profiles_root = match self.profiles_root_io(false) {
            Ok(root) => root,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let target = profiles_root.join(id.as_hyphenated());
        let info = match target.symlink_metadata() {
            Ok(info) => info,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if !info.is_dir() || redirects(&info) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to delete redirected profile root",
            ));
        }
        let canonical_target = target.canonicalize()?;
        if canonical_target.parent() != Some(profiles_root.as_path()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "profile path escaped profiles root",
            ));
        }
        remove_dir_no_follow(&target, 0)
    }

    pub(crate) fn prepare_download_staging_dir(&self) -> Result<PathBuf, AppError> {
        self.download_staging_dir_io(true)
            .map_err(map_download_fs_error("prepare_download_staging"))
    }

    pub(crate) fn open_download_part_for_write(
        &self,
        id: DownloadId,
        truncate: bool,
    ) -> Result<(fs::File, u64), AppError> {
        let dir = self.prepare_download_staging_dir()?;
        let name = format!("{}.part", id.as_hyphenated());
        validate_single_segment(&name)
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, "open_download_part"))?;
        let path = dir.join(&name);
        if let Ok(meta) = path.symlink_metadata()
            && (!meta.is_file() || redirects(&meta))
        {
            return Err(AppError::new(ErrorCode::PathInvalid, "open_download_part"));
        }
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true);
        if truncate {
            opts.truncate(true);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        let file = opts
            .open(&path)
            .map_err(map_download_fs_error("open_download_part"))?;
        let meta = file
            .metadata()
            .map_err(map_download_fs_error("open_download_part"))?;
        if !meta.is_file() || redirects(&meta) {
            return Err(AppError::new(ErrorCode::PathInvalid, "open_download_part"));
        }
        Ok((file, meta.len()))
    }

    pub(crate) fn open_download_part_for_read(&self, id: DownloadId) -> Result<fs::File, AppError> {
        let dir = self
            .download_staging_dir_io(false)
            .map_err(map_download_fs_error("read_download_part"))?;
        let name = format!("{}.part", id.as_hyphenated());
        validate_single_segment(&name)
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, "read_download_part"))?;
        let path = dir.join(&name);
        open_file_no_follow(&path).map_err(map_download_fs_error("read_download_part"))
    }

    pub(crate) fn stat_download_part(&self, id: DownloadId) -> Result<Option<u64>, AppError> {
        let dir = match self.download_staging_dir_io(false) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(map_download_fs_error("stat_download_part")(error)),
        };
        let name = format!("{}.part", id.as_hyphenated());
        let path = dir.join(name);
        match path.symlink_metadata() {
            Ok(meta) => {
                if !meta.is_file() || redirects(&meta) {
                    return Err(AppError::new(ErrorCode::PathInvalid, "stat_download_part"));
                }
                Ok(Some(meta.len()))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(map_download_fs_error("stat_download_part")(error)),
        }
    }

    pub(crate) fn remove_download_part(&self, id: DownloadId) -> Result<(), AppError> {
        let dir = match self.download_staging_dir_io(false) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(map_download_fs_error("remove_download_part")(error)),
        };
        let name = format!("{}.part", id.as_hyphenated());
        let path = dir.join(name);
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(map_download_fs_error("remove_download_part")(error)),
        };
        if !meta.is_file() || redirects(&meta) {
            return Err(AppError::new(
                ErrorCode::PathInvalid,
                "remove_download_part",
            ));
        }
        clear_windows_readonly(&path, &meta)
            .and_then(|()| fs::remove_file(&path))
            .map_err(map_download_fs_error("remove_download_part"))
    }

    pub(crate) fn list_download_part_ids(&self) -> Result<Vec<DownloadId>, AppError> {
        let dir = match self.download_staging_dir_io(false) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(map_download_fs_error("list_download_parts")(error)),
        };
        let mut ids = Vec::new();
        for entry in fs::read_dir(&dir).map_err(map_download_fs_error("list_download_parts"))? {
            let entry = entry.map_err(map_download_fs_error("list_download_parts"))?;
            let info = entry
                .path()
                .symlink_metadata()
                .map_err(map_download_fs_error("list_download_parts"))?;
            if redirects(&info) || !info.is_file() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str()
                && let Some(stem) = name.strip_suffix(".part")
                && let Ok(id) = DownloadId::parse_str(stem)
            {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    pub(crate) fn prepare_artifact_cache_dir(&self) -> Result<PathBuf, AppError> {
        self.artifact_cache_root_io(true)
            .map_err(map_download_fs_error("prepare_artifact_cache"))
    }

    pub(crate) fn publish_part_to_artifact_cache(
        &self,
        id: DownloadId,
        sha256: &str,
    ) -> Result<String, AppError> {
        let rel_path = modhub::downloads::artifact_cache_rel_path(sha256)?;
        let canonical_sha = sha256.to_ascii_lowercase();
        let staging_dir = self
            .download_staging_dir_io(false)
            .map_err(map_download_fs_error("publish_artifact"))?;
        let part_name = format!("{}.part", id.as_hyphenated());
        let part_path = staging_dir.join(part_name);
        let part_meta = part_path
            .symlink_metadata()
            .map_err(map_download_fs_error("publish_artifact"))?;
        if !part_meta.is_file() || redirects(&part_meta) {
            return Err(AppError::new(ErrorCode::PathInvalid, "publish_artifact"));
        }

        let sha_root = self.prepare_artifact_cache_dir()?;
        let prefix = &canonical_sha[..2];
        let bucket_dir = ensure_real_dir(&sha_root, prefix)
            .map_err(map_download_fs_error("publish_artifact"))?;
        let bin_name = format!("{canonical_sha}.bin");
        validate_single_segment(&bin_name)
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, "publish_artifact"))?;
        let target_path = bucket_dir.join(&bin_name);
        if let Ok(meta) = target_path.symlink_metadata() {
            if !meta.is_file() || redirects(&meta) {
                return Err(AppError::new(ErrorCode::PathInvalid, "publish_artifact"));
            }
            if verify_file_sha256_no_follow(&target_path, &canonical_sha).unwrap_or(false) {
                // Existing verified file already present; remove staging .part cleanly.
                clear_windows_readonly(&part_path, &part_meta)
                    .and_then(|()| fs::remove_file(&part_path))
                    .map_err(map_download_fs_error("publish_artifact"))?;
                return Ok(rel_path);
            }
            // Corrupted existing cache file: replace it with the freshly verified .part.
            clear_windows_readonly(&target_path, &meta)
                .and_then(|()| fs::remove_file(&target_path))
                .map_err(map_download_fs_error("publish_artifact"))?;
        }

        fs::rename(&part_path, &target_path).map_err(map_download_fs_error("publish_artifact"))?;
        Ok(rel_path)
    }

    #[allow(dead_code)]
    pub(crate) fn open_cached_artifact_for_read(
        &self,
        sha256: &str,
    ) -> Result<Option<fs::File>, AppError> {
        let _ = modhub::downloads::artifact_cache_rel_path(sha256)?;
        let canonical_sha = sha256.to_ascii_lowercase();
        let sha_root = match self.artifact_cache_root_io(false) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(map_download_fs_error("open_cached_artifact")(error)),
        };
        let bucket_dir = match verify_real_dir(&sha_root, &canonical_sha[..2]) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(map_download_fs_error("open_cached_artifact")(error)),
        };
        let bin_name = format!("{canonical_sha}.bin");
        let path = bucket_dir.join(bin_name);
        match open_file_no_follow(&path) {
            Ok(file) => Ok(Some(file)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(map_download_fs_error("open_cached_artifact")(error)),
        }
    }

    pub(crate) fn remove_cached_artifact(&self, sha256: &str) -> Result<(), AppError> {
        let _ = modhub::downloads::artifact_cache_rel_path(sha256)?;
        let canonical_sha = sha256.to_ascii_lowercase();
        let sha_root = match self.artifact_cache_root_io(false) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(map_download_fs_error("remove_cached_artifact")(error)),
        };
        let bucket_dir = match verify_real_dir(&sha_root, &canonical_sha[..2]) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(map_download_fs_error("remove_cached_artifact")(error)),
        };
        let bin_name = format!("{canonical_sha}.bin");
        let path = bucket_dir.join(bin_name);
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(map_download_fs_error("remove_cached_artifact")(error)),
        };
        if !meta.is_file() || redirects(&meta) {
            return Err(AppError::new(
                ErrorCode::PathInvalid,
                "remove_cached_artifact",
            ));
        }
        clear_windows_readonly(&path, &meta)
            .and_then(|()| fs::remove_file(&path))
            .map_err(map_download_fs_error("remove_cached_artifact"))?;
        let _ = fs::remove_dir(&bucket_dir);
        Ok(())
    }

    pub(crate) fn available_disk_bytes(&self) -> Result<u64, AppError> {
        let canonical = self
            .canonical_root_io(true)
            .map_err(map_download_fs_error("check_disk_space"))?;
        query_free_disk_bytes(&canonical).map_err(map_download_fs_error("check_disk_space"))
    }

    fn download_staging_dir_io(&self, create: bool) -> io::Result<PathBuf> {
        let canonical_root = self.canonical_root_io(create)?;
        if create {
            let staging = ensure_real_dir(&canonical_root, "staging")?;
            ensure_real_dir(&staging, "downloads")
        } else {
            let staging = verify_real_dir(&canonical_root, "staging")?;
            verify_real_dir(&staging, "downloads")
        }
    }

    fn artifact_cache_root_io(&self, create: bool) -> io::Result<PathBuf> {
        let canonical_root = self.canonical_root_io(create)?;
        if create {
            let cache = ensure_real_dir(&canonical_root, "cache")?;
            let artifacts = ensure_real_dir(&cache, "artifacts")?;
            ensure_real_dir(&artifacts, "sha256")
        } else {
            let cache = verify_real_dir(&canonical_root, "cache")?;
            let artifacts = verify_real_dir(&cache, "artifacts")?;
            verify_real_dir(&artifacts, "sha256")
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn staging_downloads_dir(&self) -> PathBuf {
        self.root.join("staging").join("downloads")
    }

    #[cfg(test)]
    pub(crate) fn artifact_cache_dir(&self) -> PathBuf {
        self.root.join("cache").join("artifacts").join("sha256")
    }

    #[cfg(test)]
    pub(crate) fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    #[cfg(test)]
    pub(crate) fn database(&self) -> PathBuf {
        self.data().join("modhub.db")
    }

    #[cfg(test)]
    pub(crate) fn profiles_root(&self) -> PathBuf {
        self.root.join("profiles")
    }
}

struct CopyBudget {
    entries: usize,
    bytes: u64,
}

fn validate_single_segment(name: &str) -> io::Result<()> {
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a single normal path segment",
        )),
    }
}

fn ensure_real_dir(parent: &Path, child_name: &str) -> io::Result<PathBuf> {
    validate_single_segment(child_name)?;
    let path = parent.join(child_name);
    match fs::create_dir(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let info = path.symlink_metadata()?;
    if !info.is_dir() || redirects(&info) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid directory or reparse point",
        ));
    }
    let canonical = path.canonicalize()?;
    if canonical.parent() != Some(parent) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory escaped parent boundary",
        ));
    }
    Ok(canonical)
}

fn verify_real_dir(parent: &Path, child_name: &str) -> io::Result<PathBuf> {
    validate_single_segment(child_name)?;
    let path = parent.join(child_name);
    let info = path.symlink_metadata()?;
    if !info.is_dir() || redirects(&info) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid directory or reparse point",
        ));
    }
    let canonical = path.canonicalize()?;
    if canonical.parent() != Some(parent) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory escaped parent boundary",
        ));
    }
    Ok(canonical)
}

fn open_file_no_follow(path: &Path) -> io::Result<fs::File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || redirects(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "opened entry is not a regular file or is a reparse point",
        ));
    }
    Ok(file)
}

fn copy_dir_no_follow(
    src: &Path,
    dst: &Path,
    depth: usize,
    budget: &mut CopyBudget,
) -> io::Result<()> {
    if depth > MAX_CLONE_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory nesting limit exceeded",
        ));
    }
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        budget.entries = budget.entries.saturating_add(1);
        if budget.entries > MAX_CLONE_ENTRIES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "clone entry count limit exceeded",
            ));
        }
        let name = entry.file_name();
        let src_path = entry.path();
        let info = src_path.symlink_metadata()?;
        if redirects(&info) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "symlink or reparse point inside profile subtree",
            ));
        }
        let dst_path = dst.join(&name);
        if info.is_dir() {
            match fs::create_dir(&dst_path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            let dst_info = dst_path.symlink_metadata()?;
            if !dst_info.is_dir() || redirects(&dst_info) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid destination directory",
                ));
            }
            copy_dir_no_follow(&src_path, &dst_path, depth + 1, budget)?;
        } else if info.is_file() {
            let src_file = open_file_no_follow(&src_path)?;
            let remaining = MAX_CLONE_BYTES.saturating_sub(budget.bytes);
            let mut dst_file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dst_path)?;
            let copied = io::copy(
                &mut src_file.take(remaining.saturating_add(1)),
                &mut dst_file,
            )?;
            if copied > remaining {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "clone size limit exceeded",
                ));
            }
            budget.bytes = budget.bytes.saturating_add(copied);
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported filesystem entry in profile",
            ));
        }
    }
    Ok(())
}

/// Removes a verified profile directory without ever traversing into nested
/// symlinks, junctions, or reparse points. Clears read-only flags on verified
/// regular files before deletion so Windows read-only files do not stall cleanup.
fn remove_dir_no_follow(dir: &Path, depth: usize) -> io::Result<()> {
    if depth > MAX_DELETE_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory nesting limit exceeded during delete",
        ));
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let info = path.symlink_metadata()?;
        if redirects(&info) {
            // Never recurse into a symlink/junction target; remove only the link entry itself.
            if is_directory_link(&info) {
                fs::remove_dir(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
        } else if info.is_dir() {
            remove_dir_no_follow(&path, depth + 1)?;
        } else {
            clear_windows_readonly(&path, &info)?;
            fs::remove_file(&path)?;
        }
    }
    fs::remove_dir(dir)
}

fn clear_windows_readonly(path: &Path, info: &Metadata) -> io::Result<()> {
    #[cfg(windows)]
    {
        let mut perms = info.permissions();
        if perms.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            fs::set_permissions(path, perms)?;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, info);
    }
    Ok(())
}

fn is_directory_link(info: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const DIRECTORY: u32 = 0x10;
        info.file_attributes() & DIRECTORY != 0
    }
    #[cfg(not(windows))]
    {
        let _ = info;
        false
    }
}

fn map_scan_io_error(error: io::Error) -> AppError {
    if error.kind() == io::ErrorKind::InvalidInput
        || error.kind() == io::ErrorKind::PermissionDenied
    {
        AppError::new(ErrorCode::PathInvalid, "scan_profile_snapshot")
    } else {
        AppError::new(ErrorCode::LocalReadFailed, "scan_profile_snapshot")
    }
}

fn modified_nanos(meta: &Metadata) -> Option<u128> {
    meta.modified().ok().and_then(|ts| {
        ts.duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_nanos())
    })
}

#[allow(clippy::too_many_arguments)]
fn scan_flat_content_dir(
    dir_path: &Path,
    prefix: &str,
    kind: &ContentKind,
    limits: ContentEnumLimits,
    cancel: &CancellationToken,
    files: &mut Vec<DiscoveredContentFile>,
    truncated: &mut bool,
    global_limit_hit: &mut bool,
    limit_reason: &mut Option<&'static str>,
) -> Result<(), AppError> {
    let entries = fs::read_dir(dir_path).map_err(map_scan_io_error)?;
    let mut visited = 0usize;
    for entry in entries {
        if cancel.is_cancelled() {
            return Err(AppError::new(
                ErrorCode::ProviderCancelled,
                "scan_profile_snapshot",
            ));
        }
        let entry = entry.map_err(map_scan_io_error)?;
        visited = visited.saturating_add(1);
        if visited > limits.max_dir_entries {
            *truncated = true;
            if limit_reason.is_none() {
                *limit_reason = Some("max_dir_entries");
            }
            return Ok(());
        }
        let path = entry.path();
        let info = path.symlink_metadata().map_err(map_scan_io_error)?;
        if redirects(&info) {
            return Err(AppError::new(
                ErrorCode::PathInvalid,
                "scan_profile_snapshot",
            ));
        }
        if !info.is_file() {
            continue;
        }
        if files.len() >= limits.max_total_entries {
            *truncated = true;
            *global_limit_hit = true;
            *limit_reason = Some("max_total_entries");
            return Ok(());
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, "scan_profile_snapshot"))?;
        if name.len() > 256 || !is_safe_path_component(&name) {
            return Err(AppError::new(
                ErrorCode::PathInvalid,
                "scan_profile_snapshot",
            ));
        }
        files.push(DiscoveredContentFile {
            relative_path: format!("{prefix}/{name}"),
            kind: kind.clone(),
            size_bytes: info.len(),
            modified_ns: modified_nanos(&info),
        });
    }
    Ok(())
}

fn scan_saves_datapacks(
    saves_dir: &Path,
    limits: ContentEnumLimits,
    cancel: &CancellationToken,
    files: &mut Vec<DiscoveredContentFile>,
    truncated: &mut bool,
    global_limit_hit: &mut bool,
    limit_reason: &mut Option<&'static str>,
) -> Result<(), AppError> {
    let entries = fs::read_dir(saves_dir).map_err(map_scan_io_error)?;
    let mut world_names: Vec<String> = Vec::new();
    let mut visited = 0usize;
    for entry in entries {
        if cancel.is_cancelled() {
            return Err(AppError::new(
                ErrorCode::ProviderCancelled,
                "scan_profile_snapshot",
            ));
        }
        let entry = entry.map_err(map_scan_io_error)?;
        visited = visited.saturating_add(1);
        if visited > limits.max_dir_entries {
            *truncated = true;
            if limit_reason.is_none() {
                *limit_reason = Some("max_dir_entries");
            }
            break;
        }
        let path = entry.path();
        let info = path.symlink_metadata().map_err(map_scan_io_error)?;
        if redirects(&info) {
            return Err(AppError::new(
                ErrorCode::PathInvalid,
                "scan_profile_snapshot",
            ));
        }
        if !info.is_dir() {
            continue;
        }
        let world_name = entry
            .file_name()
            .into_string()
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, "scan_profile_snapshot"))?;
        if world_name.len() > 256 || !is_safe_path_component(&world_name) {
            return Err(AppError::new(
                ErrorCode::PathInvalid,
                "scan_profile_snapshot",
            ));
        }
        world_names.push(world_name);
    }
    world_names.sort();
    if world_names.len() > limits.max_worlds {
        world_names.truncate(limits.max_worlds);
        *truncated = true;
        if limit_reason.is_none() {
            *limit_reason = Some("max_worlds");
        }
    }
    for world_name in world_names {
        if cancel.is_cancelled() {
            return Err(AppError::new(
                ErrorCode::ProviderCancelled,
                "scan_profile_snapshot",
            ));
        }
        if *global_limit_hit {
            break;
        }
        let world_dir = match verify_real_dir(saves_dir, &world_name) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(map_scan_io_error(error)),
        };
        let datapacks_dir = match verify_real_dir(&world_dir, "datapacks") {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(map_scan_io_error(error)),
        };
        let prefix = format!("saves/{world_name}/datapacks");
        scan_flat_content_dir(
            &datapacks_dir,
            &prefix,
            &ContentKind::DataPack,
            limits,
            cancel,
            files,
            truncated,
            global_limit_hit,
            limit_reason,
        )?;
    }
    Ok(())
}

fn verify_file_sha256_no_follow(path: &Path, expected_sha256: &str) -> io::Result<bool> {
    let mut file = open_file_no_follow(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()).eq_ignore_ascii_case(expected_sha256))
}

fn map_download_fs_error(op: &'static str) -> impl FnOnce(io::Error) -> AppError {
    move |error| {
        if is_disk_full_error(&error) {
            AppError::new(ErrorCode::DiskFull, op)
        } else if error.kind() == io::ErrorKind::InvalidInput
            || error.kind() == io::ErrorKind::PermissionDenied
        {
            AppError::new(ErrorCode::PathInvalid, op)
        } else {
            AppError::new(ErrorCode::DownloadStorageFailed, op)
        }
    }
}

pub(crate) fn is_disk_full_error(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::StorageFull {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_HANDLE_DISK_FULL (39) and ERROR_DISK_FULL (112)
        matches!(error.raw_os_error(), Some(39 | 112))
    }
    #[cfg(not(windows))]
    {
        matches!(error.raw_os_error(), Some(28))
    }
}

#[cfg(windows)]
fn query_free_disk_bytes(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            lpDirectoryName: *const u16,
            lpFreeBytesAvailableToCaller: *mut u64,
            lpTotalNumberOfBytes: *mut u64,
            lpTotalNumberOfFreeBytes: *mut u64,
        ) -> i32;
    }
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_to_caller: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;
    // SAFETY: `wide` is a valid null-terminated UTF-16 string and output pointers are valid stack locals.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_to_caller,
            &mut total,
            &mut total_free,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(free_to_caller)
    }
}

#[cfg(not(windows))]
fn query_free_disk_bytes(_path: &Path) -> io::Result<u64> {
    Ok(u64::MAX)
}

fn redirects(info: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        info.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        info.file_type().is_symlink()
    }
}
