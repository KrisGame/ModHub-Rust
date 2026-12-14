//! Safe, race-aware, no-follow filesystem operations for transactional
//! installation staging, backups, game-directory application, lockfile
//! publication, rollback, and archive safety validation (§11.3, INST-02–05).

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use modhub::{
    error::{AppError, ErrorCode},
    install::{ArchiveSafetyLimits, InstallTransactionId, validate_archive_entry_path},
    lockfile::{MAX_LOCKFILE_BYTES, is_safe_path_component},
    profiles::ProfileId,
};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use tokio_util::sync::CancellationToken;
use zip::{ZipReadOptions, read::Config, unstable::read::ZipIterable};

use super::{
    AppPaths, CapDir, CapOpenOptions, DirExt, FollowSymlinks, OpenOptionsFollowExt,
    clear_windows_readonly, ensure_real_dir, is_disk_full_error, open_file_no_follow, redirects,
    remove_dir_no_follow, validate_single_segment, verify_real_dir,
};

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct InstallTxDirs {
    pub(crate) tx_root: PathBuf,
    pub(crate) backup_dir: PathBuf,
    pub(crate) staged_dir: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BackupFileMeta {
    pub(crate) rel_path: String,
    pub(crate) size_bytes: u64,
    pub(crate) sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StagedFileMeta {
    pub(crate) rel_path: String,
    pub(crate) size_bytes: u64,
    pub(crate) sha256: String,
    pub(crate) sha1: String,
    pub(crate) sha512: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum InspectedFileState {
    Missing,
    Present {
        size_bytes: u64,
        sha256: String,
        sha1: String,
        sha512: String,
    },
}

impl AppPaths {
    pub(crate) fn open_profile_content_file(
        &self,
        profile_id: ProfileId,
        relative_path: &str,
    ) -> Result<File, AppError> {
        const OP: &str = "open_profile_content_file";
        let segments = split_validated_rel_path(relative_path)?;
        let (filename, parents) = segments
            .split_last()
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, OP))?;
        let mut dir = self.open_verified_profile_game_dir(profile_id)?;
        for segment in parents {
            dir = dir
                .open_dir_nofollow(segment)
                .map_err(map_install_fs_error(OP))?;
        }
        let info = dir
            .symlink_metadata(filename)
            .map_err(map_install_fs_error(OP))?;
        if !info.is_file() {
            return Err(AppError::new(ErrorCode::PathInvalid, OP));
        }
        let mut options = cap_std::fs::OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        let file = dir
            .open_with(filename, &options)
            .map_err(map_install_fs_error(OP))?
            .into_std();
        let info = file.metadata().map_err(map_install_fs_error(OP))?;
        if !info.is_file() || redirects(&info) {
            return Err(AppError::new(ErrorCode::PathInvalid, OP));
        }
        Ok(file)
    }

    fn open_install_stage(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        op: &'static str,
    ) -> Result<CapDir, AppError> {
        let mut dir = self.open_verified_profile_root_dir(profile_id, op)?;
        for segment in ["meta", "install", &tx_id.as_hyphenated(), "staged"] {
            dir = dir
                .open_dir_nofollow(segment)
                .map_err(map_install_fs_error(op))?;
        }
        Ok(dir)
    }

    fn open_content_parent<'a>(
        &self,
        profile_id: ProfileId,
        relative_path: &'a str,
        create_missing: bool,
        op: &'static str,
    ) -> Result<(CapDir, &'a str), AppError> {
        let segments = split_validated_rel_path(relative_path)?;
        let (filename, parents) = segments
            .split_last()
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, op))?;
        let datapack = parents.first() == Some(&"saves");
        if datapack && create_missing {
            let world = parents
                .get(1)
                .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, op))?;
            self.verify_datapack_world(profile_id, world)?;
        }
        let mut dir = self.open_verified_profile_game_dir(profile_id)?;
        for (index, segment) in parents.iter().enumerate() {
            let next = match dir.open_dir_nofollow(segment) {
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && create_missing
                        && (!datapack || index >= 2) =>
                {
                    match dir.create_dir(segment) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(map_install_fs_error(op)(error)),
                    }
                    dir.open_dir_nofollow(segment)
                }
                result => result,
            };
            dir = next.map_err(map_install_fs_error(op))?;
        }
        Ok((dir, filename))
    }

    pub(crate) fn apply_local_staged_file(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        target_rel_path: &str,
        source_rel_path: Option<&str>,
        expected_sha256: &str,
    ) -> Result<(), AppError> {
        const OP: &str = "apply_local_staged_file";
        let stage = self.open_install_stage(profile_id, tx_id, OP)?;
        let mut staged = open_regular_cap_file(&stage, "0.stage", OP)?;
        if sha256_reader(&mut staged, OP)? != expected_sha256 {
            return Err(AppError::new(ErrorCode::HashMismatch, OP));
        }
        let (target, target_name) =
            self.open_content_parent(profile_id, target_rel_path, true, OP)?;
        if let Some(source) = source_rel_path {
            let (source_dir, source_name) =
                self.open_content_parent(profile_id, source, false, OP)?;
            let old = open_regular_cap_file(&source_dir, source_name, OP)?;
            // Move first into a private, journal-owned directory to preserve any
            // unexpected replacement that happened after the previous backup check.
            stage
                .symlink_metadata("local-source")
                .err()
                .filter(|error| error.kind() == io::ErrorKind::NotFound)
                .ok_or_else(|| AppError::new(ErrorCode::InstallConflict, OP))?;
            source_dir
                .rename(source_name, &stage, "local-source")
                .map_err(map_install_fs_error(OP))?;
            let moved = open_regular_cap_file(&stage, "local-source", OP);
            let verified = moved.and_then(|mut moved| {
                Ok(same_file(&old, &moved, OP)?
                    && sha256_reader(&mut moved, OP)? == expected_sha256)
            });
            if !matches!(verified, Ok(true)) {
                // Retain the quarantine if the original name has been occupied.
                if stage
                    .hard_link("local-source", &source_dir, source_name)
                    .is_ok()
                {
                    let _ = stage.remove_file("local-source");
                }
                return Err(AppError::new(ErrorCode::InstallConflict, OP));
            }
        }
        stage
            .hard_link("0.stage", &target, target_name)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    AppError::new(ErrorCode::InstallConflict, OP)
                } else {
                    map_install_fs_error(OP)(error)
                }
            })?;
        // Keep the staging link until finalization as a durable identity witness.
        let published = open_regular_cap_file(&target, target_name, OP)?;
        if !same_file(&published, &staged, OP)? {
            return Err(AppError::new(ErrorCode::InstallConflict, OP));
        }
        Ok(())
    }

    pub(crate) fn owns_local_target(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        target_rel_path: &str,
    ) -> Result<bool, AppError> {
        const OP: &str = "owns_local_target";
        let stage = self.open_install_stage(profile_id, tx_id, OP)?;
        let staged = open_regular_cap_file(&stage, "0.stage", OP)?;
        let (target, name) = self.open_content_parent(profile_id, target_rel_path, false, OP)?;
        let published = open_regular_cap_file(&target, name, OP)?;
        same_file(&staged, &published, OP)
    }

    pub(crate) fn verify_local_quarantine(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        expected: &str,
    ) -> Result<bool, AppError> {
        const OP: &str = "verify_local_quarantine";
        let stage = self.open_install_stage(profile_id, tx_id, OP)?;
        match stage.symlink_metadata("local-source") {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(map_install_fs_error(OP)(error)),
            Ok(_) => {
                let mut file = open_regular_cap_file(&stage, "local-source", OP)?;
                Ok(sha256_reader(&mut file, OP)? == expected)
            }
        }
    }

    pub(crate) fn remove_owned_local_target(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        target: &str,
        expected_sha: &str,
    ) -> Result<(), AppError> {
        const OP: &str = "remove_owned_local_target";
        if self.inspect_profile_game_file(profile_id, target)? == InspectedFileState::Missing {
            return Ok(());
        }
        let stage = self.open_install_stage(profile_id, tx_id, OP)?;
        let witness = open_regular_cap_file(&stage, "0.stage", OP)?;
        let (target_dir, name) = self.open_content_parent(profile_id, target, false, OP)?;
        let published = open_regular_cap_file(&target_dir, name, OP)?;
        if !same_file(&published, &witness, OP)? {
            return Err(AppError::new(ErrorCode::InstallConflict, OP));
        }
        stage
            .symlink_metadata("rollback-target")
            .err()
            .filter(|error| error.kind() == io::ErrorKind::NotFound)
            .ok_or_else(|| AppError::new(ErrorCode::InstallConflict, OP))?;
        target_dir
            .rename(name, &stage, "rollback-target")
            .map_err(map_install_fs_error(OP))?;
        let verified =
            open_regular_cap_file(&stage, "rollback-target", OP).and_then(|mut moved| {
                Ok(same_file(&moved, &witness, OP)?
                    && sha256_reader(&mut moved, OP)? == expected_sha)
            });
        if !matches!(verified, Ok(true)) {
            if stage
                .hard_link("rollback-target", &target_dir, name)
                .is_ok()
            {
                let _ = stage.remove_file("rollback-target");
            }
            return Err(AppError::new(ErrorCode::InstallConflict, OP));
        }
        // The journal cleanup removes the private link after rollback completes.
        Ok(())
    }

    pub(crate) fn restore_local_backup(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        backup_rel_path: &str,
        backup_sha256: &str,
        target_rel_path: &str,
    ) -> Result<(), AppError> {
        const OP: &str = "restore_local_backup";
        let (target_dir, target_name) =
            self.open_content_parent(profile_id, target_rel_path, false, OP)?;
        match target_dir.symlink_metadata(target_name) {
            Ok(meta) if meta.is_file() => {
                let mut existing = open_regular_cap_file(&target_dir, target_name, OP)?;
                return if sha256_reader(&mut existing, OP)? == backup_sha256 {
                    Ok(())
                } else {
                    Err(AppError::new(ErrorCode::InstallConflict, OP))
                };
            }
            Ok(_) => return Err(AppError::new(ErrorCode::PathInvalid, OP)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(map_install_fs_error(OP)(error)),
        }
        let name = backup_rel_path
            .strip_prefix("backup/")
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, OP))?;
        validate_single_segment(name).map_err(map_install_fs_error(OP))?;
        let mut dir = self.open_verified_profile_root_dir(profile_id, OP)?;
        for segment in ["meta", "install", &tx_id.as_hyphenated(), "backup"] {
            dir = dir
                .open_dir_nofollow(segment)
                .map_err(map_install_fs_error(OP))?;
        }
        let backup = open_regular_cap_file(&dir, name, OP)?;
        let stage = self.open_install_stage(profile_id, tx_id, OP)?;
        let restore_name = format!("local-restore-{}", uuid::Uuid::new_v4());
        let mut options = CapOpenOptions::new();
        options
            .write(true)
            .create_new(true)
            .follow(FollowSymlinks::No);
        let mut restore = stage
            .open_with(&restore_name, &options)
            .map_err(map_install_fs_error(OP))?;
        let max = 128 * 1024 * 1024;
        if io::copy(&mut backup.take(max + 1), &mut restore).map_err(map_install_fs_error(OP))?
            > max
        {
            return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
        }
        restore.sync_all().map_err(map_install_fs_error(OP))?;
        drop(restore);
        let mut restore = open_regular_cap_file(&stage, &restore_name, OP)?;
        if sha256_reader(&mut restore, OP)? != backup_sha256 {
            return Err(AppError::new(ErrorCode::HashMismatch, OP));
        }
        stage
            .hard_link(&restore_name, &target_dir, target_name)
            .map_err(|error| match error.kind() {
                io::ErrorKind::AlreadyExists => AppError::new(ErrorCode::InstallConflict, OP),
                _ => map_install_fs_error(OP)(error),
            })
    }

    pub(crate) fn prepare_install_tx_dirs(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
    ) -> Result<InstallTxDirs, AppError> {
        const OP: &str = "prepare_install_tx_dirs";
        self.prepare_install_tx_dirs_io(profile_id, tx_id)
            .map_err(map_install_fs_error(OP))
    }

    pub(crate) fn cleanup_install_tx_dirs(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
    ) -> Result<(), AppError> {
        const OP: &str = "cleanup_install_tx_dirs";
        let dirs = self.verify_profile_dir(profile_id)?;
        let meta_dir = match verify_real_dir(&dirs.root, "meta") {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let install_dir = match verify_real_dir(&meta_dir, "install") {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let tx_name = tx_id.as_hyphenated();
        let tx_dir = match verify_real_dir(&install_dir, &tx_name) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        remove_dir_no_follow(&tx_dir, 0).map_err(map_install_fs_error(OP))
    }

    #[allow(dead_code)]
    pub(crate) fn install_tx_dirs_exist(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
    ) -> Result<bool, AppError> {
        const OP: &str = "check_install_tx_dirs";
        let dirs = self.verify_profile_dir(profile_id)?;
        let meta_dir = match verify_real_dir(&dirs.root, "meta") {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let install_dir = match verify_real_dir(&meta_dir, "install") {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        match verify_real_dir(&install_dir, &tx_id.as_hyphenated()) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(map_install_fs_error(OP)(e)),
        }
    }

    pub(crate) fn list_profile_install_tx_dirs(
        &self,
        profile_id: ProfileId,
    ) -> Result<Vec<String>, AppError> {
        const OP: &str = "list_profile_install_tx_dirs";
        let dirs = self.verify_profile_dir(profile_id)?;
        let meta_dir = match verify_real_dir(&dirs.root, "meta") {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let install_dir = match verify_real_dir(&meta_dir, "install") {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let mut out = Vec::new();
        for entry in fs::read_dir(&install_dir).map_err(map_install_fs_error(OP))? {
            let entry = entry.map_err(map_install_fs_error(OP))?;
            let meta = entry
                .path()
                .symlink_metadata()
                .map_err(map_install_fs_error(OP))?;
            if redirects(&meta) {
                return Err(AppError::new(ErrorCode::PathInvalid, OP));
            }
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| AppError::new(ErrorCode::PathInvalid, OP))?;
            validate_single_segment(&name).map_err(map_install_fs_error(OP))?;
            if meta.is_dir() {
                out.push(name);
            }
        }
        out.sort();
        Ok(out)
    }

    pub(crate) fn list_profiles_with_install_tx_dirs(&self) -> Result<Vec<ProfileId>, AppError> {
        const OP: &str = "list_profiles_with_install_tx_dirs";
        let root = match self.canonical_root_io(false) {
            Ok(r) => r,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let profiles_dir = match verify_real_dir(&root, "profiles") {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let mut out = Vec::new();
        for entry in fs::read_dir(&profiles_dir).map_err(map_install_fs_error(OP))? {
            let entry = entry.map_err(map_install_fs_error(OP))?;
            let name = match entry.file_name().into_string() {
                Ok(n) => n,
                Err(_) => continue,
            };
            let Ok(pid) = ProfileId::parse_str(&name) else {
                continue;
            };
            let meta = entry
                .path()
                .symlink_metadata()
                .map_err(map_install_fs_error(OP))?;
            if redirects(&meta) || !meta.is_dir() {
                if redirects(&meta) {
                    out.push(pid);
                }
                continue;
            }
            match self.list_profile_install_tx_dirs(pid) {
                Ok(dirs) if !dirs.is_empty() => out.push(pid),
                Err(err)
                    if matches!(
                        serde_json::to_value(&err)
                            .ok()
                            .and_then(|v| v.get("code").and_then(|c| c.as_str()).map(str::to_owned))
                            .as_deref(),
                        Some("PATH_INVALID")
                    ) =>
                {
                    out.push(pid);
                }
                _ => {}
            }
        }
        Ok(out)
    }

    pub(crate) fn remove_tx_dir_by_name(
        &self,
        profile_id: ProfileId,
        dir_name: &str,
    ) -> Result<(), AppError> {
        const OP: &str = "cleanup_install_tx_dir";
        validate_single_segment(dir_name).map_err(map_install_fs_error(OP))?;
        let dirs = self.verify_profile_dir(profile_id)?;
        let meta_dir = match verify_real_dir(&dirs.root, "meta") {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let install_dir = match verify_real_dir(&meta_dir, "install") {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let tx_dir = match verify_real_dir(&install_dir, dir_name) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        remove_dir_no_follow(&tx_dir, 0).map_err(map_install_fs_error(OP))
    }

    pub(crate) fn inspect_profile_game_file(
        &self,
        profile_id: ProfileId,
        rel_path: &str,
    ) -> Result<InspectedFileState, AppError> {
        const OP: &str = "inspect_profile_game_file";
        let dirs = self.verify_profile_dir(profile_id)?;
        let segments = split_validated_rel_path(rel_path)?;
        let (filename, parent_segments) = segments
            .split_last()
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, OP))?;
        let mut cur = dirs.game;
        for seg in parent_segments {
            match verify_real_dir(&cur, seg) {
                Ok(next) => cur = next,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Ok(InspectedFileState::Missing);
                }
                Err(e) => return Err(map_install_fs_error(OP)(e)),
            }
        }
        inspect_regular_file_no_follow(&cur.join(filename), OP)
    }

    pub(crate) fn inspect_tx_backup_file(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        backup_rel_path: &str,
    ) -> Result<InspectedFileState, AppError> {
        const OP: &str = "inspect_tx_backup_file";
        let backup_name = backup_rel_path
            .strip_prefix("backup/")
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, OP))?;
        validate_single_segment(backup_name).map_err(map_install_fs_error(OP))?;
        let dirs = self.verify_profile_dir(profile_id)?;
        let meta = match verify_real_dir(&dirs.root, "meta") {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(InspectedFileState::Missing);
            }
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let install_root = match verify_real_dir(&meta, "install") {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(InspectedFileState::Missing);
            }
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let tx_root = match verify_real_dir(&install_root, &tx_id.as_hyphenated()) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(InspectedFileState::Missing);
            }
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let backup_dir = match verify_real_dir(&tx_root, "backup") {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(InspectedFileState::Missing);
            }
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        inspect_regular_file_no_follow(&backup_dir.join(backup_name), OP)
    }

    pub(crate) fn inspect_tx_staged_file(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        staged_rel_path: &str,
    ) -> Result<InspectedFileState, AppError> {
        const OP: &str = "inspect_tx_staged_file";
        let stage_name = staged_rel_path
            .strip_prefix("staged/")
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, OP))?;
        validate_single_segment(stage_name).map_err(map_install_fs_error(OP))?;
        let dirs = self.verify_profile_dir(profile_id)?;
        let meta = match verify_real_dir(&dirs.root, "meta") {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(InspectedFileState::Missing);
            }
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let install_root = match verify_real_dir(&meta, "install") {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(InspectedFileState::Missing);
            }
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let tx_root = match verify_real_dir(&install_root, &tx_id.as_hyphenated()) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(InspectedFileState::Missing);
            }
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let staged_dir = match verify_real_dir(&tx_root, "staged") {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(InspectedFileState::Missing);
            }
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        inspect_regular_file_no_follow(&staged_dir.join(stage_name), OP)
    }

    pub(crate) fn read_tx_lockfile_backup_bytes(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
    ) -> Result<Option<(Vec<u8>, String)>, AppError> {
        const OP: &str = "read_tx_lockfile_backup";
        let dirs = self.verify_profile_dir(profile_id)?;
        let meta = match verify_real_dir(&dirs.root, "meta") {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let install_root = match verify_real_dir(&meta, "install") {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let tx_root = match verify_real_dir(&install_root, &tx_id.as_hyphenated()) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let backup_dir = match verify_real_dir(&tx_root, "backup") {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        let backup_abs = backup_dir.join("lockfile.json.bak");
        let meta = match backup_abs.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        if !meta.is_file() || redirects(&meta) {
            return Err(AppError::new(ErrorCode::PathInvalid, OP));
        }
        if meta.len() > MAX_LOCKFILE_BYTES {
            return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
        }
        let mut src = open_file_no_follow(&backup_abs).map_err(map_install_fs_error(OP))?;
        let mut bytes = Vec::new();
        Read::by_ref(&mut src)
            .take(MAX_LOCKFILE_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(map_install_fs_error(OP))?;
        if bytes.len() as u64 > MAX_LOCKFILE_BYTES {
            return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
        }
        let sha256 = hex::encode(Sha256::digest(&bytes));
        Ok(Some((bytes, sha256)))
    }

    /// Checks all parent components in `profiles/<uuid>/game/` without following
    /// symlinks/junctions/reparse points, and checks for case-insensitive file
    /// collisions in the target directory.
    pub(crate) fn check_game_target_safety_and_collision(
        &self,
        profile_id: ProfileId,
        target_rel_path: &str,
        allowed_existing_rel_path: Option<&str>,
    ) -> Result<(), AppError> {
        const OP: &str = "check_install_target_path";
        let dirs = self.verify_profile_dir(profile_id)?;
        let segments = split_validated_rel_path(target_rel_path)?;
        let (filename, parent_segments) = segments
            .split_last()
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, OP))?;

        let mut cur = dirs.game;
        for seg in parent_segments {
            match verify_real_dir(&cur, seg) {
                Ok(next) => cur = next,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    // Parent directory does not exist yet -> cannot contain a colliding file.
                    return Ok(());
                }
                Err(e) => return Err(map_install_fs_error(OP)(e)),
            }
        }

        let target_folded = filename.to_lowercase();
        let allowed_folded = allowed_existing_rel_path.map(str::to_lowercase);
        let candidate_rel_folded = target_rel_path.to_lowercase();

        for entry in fs::read_dir(&cur).map_err(map_install_fs_error(OP))? {
            let entry = entry.map_err(map_install_fs_error(OP))?;
            let meta = entry
                .path()
                .symlink_metadata()
                .map_err(map_install_fs_error(OP))?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| AppError::new(ErrorCode::PathInvalid, OP))?;
            if name.to_lowercase() == target_folded {
                if redirects(&meta) || !meta.is_file() {
                    return Err(AppError::new(ErrorCode::PathInvalid, OP));
                }
                if allowed_folded.as_deref() != Some(candidate_rel_folded.as_str()) {
                    return Err(AppError::new(ErrorCode::InstallConflict, OP));
                }
            }
        }
        Ok(())
    }

    /// Backs up an existing file from `profiles/<uuid>/game/<source_rel_path>`
    /// into `profiles/<uuid>/meta/install/<tx_id>/backup/<op_index>.bak`,
    /// verifying no-follow handles and snapshot hash/size consistency.
    pub(crate) fn backup_profile_game_file(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        op_index: usize,
        source_rel_path: &str,
        expected_sha256: Option<&str>,
        expected_size: Option<u64>,
    ) -> Result<BackupFileMeta, AppError> {
        const OP: &str = "backup_profile_file";
        let tx_dirs = self.prepare_install_tx_dirs(profile_id, tx_id)?;
        let src_path = self.resolve_existing_game_file_path(profile_id, source_rel_path, OP)?;
        let mut src_file = open_file_no_follow(&src_path).map_err(map_install_fs_error(OP))?;
        let src_meta = src_file.metadata().map_err(map_install_fs_error(OP))?;
        if !src_meta.is_file() || redirects(&src_meta) {
            return Err(AppError::new(ErrorCode::PathInvalid, OP));
        }
        if let Some(exp_size) = expected_size
            && src_meta.len() != exp_size
        {
            return Err(AppError::new(ErrorCode::InstallConflict, OP));
        }

        let backup_name = format!("{op_index}.bak");
        validate_single_segment(&backup_name).map_err(map_install_fs_error(OP))?;
        let backup_abs = tx_dirs.backup_dir.join(&backup_name);
        if let Ok(existing_meta) = backup_abs.symlink_metadata() {
            if !existing_meta.is_file() || redirects(&existing_meta) {
                return Err(AppError::new(ErrorCode::PathInvalid, OP));
            }
            clear_windows_readonly(&backup_abs, &existing_meta)
                .and_then(|()| fs::remove_file(&backup_abs))
                .map_err(map_install_fs_error(OP))?;
        }

        let mut dst_file =
            open_create_new_no_follow(&backup_abs).map_err(map_install_fs_error(OP))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = src_file.read(&mut buf).map_err(map_install_fs_error(OP))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            dst_file
                .write_all(&buf[..n])
                .map_err(map_install_fs_error(OP))?;
            total = total.saturating_add(n as u64);
        }
        dst_file.sync_all().map_err(map_install_fs_error(OP))?;
        let sha256 = hex::encode(hasher.finalize());

        if let Some(exp_sha) = expected_sha256
            && !sha256.eq_ignore_ascii_case(exp_sha)
        {
            let _ = fs::remove_file(&backup_abs);
            return Err(AppError::new(ErrorCode::InstallConflict, OP));
        }

        Ok(BackupFileMeta {
            rel_path: format!("backup/{backup_name}"),
            size_bytes: total,
            sha256,
        })
    }

    /// Streams an already-opened verified cache file handle into transaction
    /// staging, verifies hashes/size, and performs archive safety inspection.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stage_verified_artifact_file(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        op_index: usize,
        src_file: &mut (impl Read + Seek),
        expected_size: Option<u64>,
        expected_sha256: &str,
        archive_limits: &ArchiveSafetyLimits,
        cancel: &CancellationToken,
    ) -> Result<StagedFileMeta, AppError> {
        const OP: &str = "stage_install_artifact";
        let stage_name = format!("{op_index}.stage");
        let mut dir = self
            .open_verified_profile_root_dir(profile_id, OP)?
            .open_dir_nofollow("meta")
            .map_err(map_install_fs_error(OP))?;
        for segment in ["install", &tx_id.as_hyphenated()] {
            dir = open_or_create_cap_dir(&dir, segment).map_err(map_install_fs_error(OP))?;
        }
        let stage = open_or_create_cap_dir(&dir, "staged").map_err(map_install_fs_error(OP))?;
        // The backup phase expects both transaction directories to exist.
        open_or_create_cap_dir(&dir, "backup").map_err(map_install_fs_error(OP))?;

        src_file
            .seek(SeekFrom::Start(0))
            .map_err(map_install_fs_error(OP))?;

        let mut options = CapOpenOptions::new();
        options
            .read(true)
            .write(true)
            .create_new(true)
            .follow(FollowSymlinks::No);
        let mut dst = stage
            .open_with(&stage_name, &options)
            .map_err(map_install_fs_error(OP))?;
        let outcome = (|| {
            let mut h256 = Sha256::new();
            let mut h1 = Sha1::new();
            let mut h512 = Sha512::new();
            let mut buf = [0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                if cancel.is_cancelled() {
                    return Err(AppError::new(ErrorCode::ProviderCancelled, OP));
                }
                let n = src_file.read(&mut buf).map_err(map_install_fs_error(OP))?;
                if n == 0 {
                    break;
                }
                total = total.saturating_add(n as u64);
                if expected_size.is_some_and(|expected| total > expected) {
                    return Err(AppError::new(ErrorCode::HashMismatch, OP));
                }
                let slice = &buf[..n];
                h256.update(slice);
                h1.update(slice);
                h512.update(slice);
                dst.write_all(slice).map_err(map_install_fs_error(OP))?;
            }
            dst.sync_all().map_err(map_install_fs_error(OP))?;

            let sha256 = hex::encode(h256.finalize());
            let sha1 = hex::encode(h1.finalize());
            let sha512 = hex::encode(h512.finalize());

            if !sha256.eq_ignore_ascii_case(expected_sha256)
                || expected_size.is_some_and(|exp| exp != total)
            {
                return Err(AppError::new(ErrorCode::HashMismatch, OP));
            }

            let mut check_file = dst.into_std();
            validate_zip_archive(&mut check_file, total, archive_limits, Some(cancel))?;

            Ok(StagedFileMeta {
                rel_path: format!("staged/{stage_name}"),
                size_bytes: total,
                sha256,
                sha1,
                sha512,
            })
        })();
        if outcome.is_err() {
            let _ = stage.remove_file(&stage_name);
        }
        outcome
    }

    /// Applies a staged file into `profiles/<uuid>/game/<target_rel_path>`,
    /// optionally removing the old `remove_source_rel_path` (already backed up).
    pub(crate) fn apply_staged_file_to_game(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        staged_rel_path: &str,
        target_rel_path: &str,
        remove_source_rel_path: Option<&str>,
    ) -> Result<(), AppError> {
        const OP: &str = "apply_staged_file";
        let tx_dirs = self
            .verify_install_tx_dirs_io(profile_id, tx_id)
            .map_err(map_install_fs_error(OP))?;
        let stage_name = staged_rel_path
            .strip_prefix("staged/")
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, OP))?;
        validate_single_segment(stage_name).map_err(map_install_fs_error(OP))?;
        let staged_abs = tx_dirs.staged_dir.join(stage_name);
        let staged_meta = staged_abs
            .symlink_metadata()
            .map_err(map_install_fs_error(OP))?;
        if !staged_meta.is_file() || redirects(&staged_meta) {
            return Err(AppError::new(ErrorCode::PathInvalid, OP));
        }

        self.check_game_target_safety_and_collision(
            profile_id,
            target_rel_path,
            remove_source_rel_path,
        )?;

        if let Some(src_rel) = remove_source_rel_path {
            self.remove_game_file_for_install(profile_id, src_rel)?;
        }

        let target_abs = self.resolve_game_file_path_for_create(profile_id, target_rel_path, OP)?;
        // Use atomic hard_link + unlink of the transaction-private staged file
        // so creation fails atomically with AlreadyExists if a concurrent file
        // appears at `target_abs` (eliminating rename-overwrite TOCTOU).
        match fs::hard_link(&staged_abs, &target_abs) {
            Ok(()) => {
                let _ = fs::remove_file(&staged_abs);
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                Err(AppError::new(ErrorCode::InstallConflict, OP))
            }
            Err(e) => Err(map_install_fs_error(OP)(e)),
        }
    }

    pub(crate) fn remove_game_file_for_install(
        &self,
        profile_id: ProfileId,
        source_rel_path: &str,
    ) -> Result<(), AppError> {
        const OP: &str = "remove_profile_file";
        let path = self.resolve_existing_game_file_path(profile_id, source_rel_path, OP)?;
        let meta = path.symlink_metadata().map_err(map_install_fs_error(OP))?;
        if !meta.is_file() || redirects(&meta) {
            return Err(AppError::new(ErrorCode::PathInvalid, OP));
        }
        clear_windows_readonly(&path, &meta)
            .and_then(|()| fs::remove_file(&path))
            .map_err(map_install_fs_error(OP))
    }

    pub(crate) fn remove_game_file_if_exists_for_rollback(
        &self,
        profile_id: ProfileId,
        target_rel_path: &str,
        expected_sha256: Option<&str>,
        fail_on_hash_mismatch: bool,
    ) -> Result<(), AppError> {
        const OP: &str = "rollback_remove_file";
        let dirs = self.verify_profile_dir(profile_id)?;
        let segments = split_validated_rel_path(target_rel_path)?;
        let (filename, parent_segments) = segments
            .split_last()
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, OP))?;
        let mut cur = dirs.game;
        for seg in parent_segments {
            match verify_real_dir(&cur, seg) {
                Ok(next) => cur = next,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(map_install_fs_error(OP)(e)),
            }
        }
        let path = cur.join(filename);
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        if !meta.is_file() || redirects(&meta) {
            return Err(AppError::new(ErrorCode::PathInvalid, OP));
        }
        if let Some(exp_sha) = expected_sha256 {
            let mut file = open_file_no_follow(&path).map_err(map_install_fs_error(OP))?;
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 32 * 1024];
            loop {
                let n = file.read(&mut buf).map_err(map_install_fs_error(OP))?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            let actual = hex::encode(hasher.finalize());
            if !actual.eq_ignore_ascii_case(exp_sha) {
                if fail_on_hash_mismatch {
                    return Err(AppError::new(ErrorCode::InstallConflict, OP));
                }
                return Ok(());
            }
        }
        clear_windows_readonly(&path, &meta)
            .and_then(|()| fs::remove_file(&path))
            .map_err(map_install_fs_error(OP))
    }

    /// Restores a verified backup file back into `profiles/<uuid>/game/<target_rel_path>`
    /// via a temporary copy + sync + rename so the backup remains intact until
    /// rollback finishes.
    pub(crate) fn restore_backup_to_game(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        backup_rel_path: &str,
        backup_sha256: &str,
        target_rel_path: &str,
    ) -> Result<(), AppError> {
        const OP: &str = "rollback_restore_backup";
        let tx_dirs = self
            .verify_install_backup_and_ensure_staged_io(profile_id, tx_id)
            .map_err(map_install_fs_error(OP))?;
        let backup_name = backup_rel_path
            .strip_prefix("backup/")
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, OP))?;
        validate_single_segment(backup_name).map_err(map_install_fs_error(OP))?;
        let backup_abs = tx_dirs.backup_dir.join(backup_name);
        let mut src = open_file_no_follow(&backup_abs).map_err(map_install_fs_error(OP))?;

        let tmp_name = format!("restore-{backup_name}");
        validate_single_segment(&tmp_name).map_err(map_install_fs_error(OP))?;
        let tmp_abs = tx_dirs.staged_dir.join(&tmp_name);
        if let Ok(m) = tmp_abs.symlink_metadata() {
            if !m.is_file() || redirects(&m) {
                return Err(AppError::new(ErrorCode::PathInvalid, OP));
            }
            let _ = clear_windows_readonly(&tmp_abs, &m).and_then(|()| fs::remove_file(&tmp_abs));
        }

        let mut dst = open_create_new_no_follow(&tmp_abs).map_err(map_install_fs_error(OP))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = src.read(&mut buf).map_err(map_install_fs_error(OP))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            dst.write_all(&buf[..n]).map_err(map_install_fs_error(OP))?;
        }
        dst.sync_all().map_err(map_install_fs_error(OP))?;
        drop(dst);

        let actual_sha = hex::encode(hasher.finalize());
        if !actual_sha.eq_ignore_ascii_case(backup_sha256) {
            let _ = fs::remove_file(&tmp_abs);
            return Err(AppError::new(ErrorCode::HashMismatch, OP));
        }

        let target_abs = self.resolve_game_file_path_for_create(profile_id, target_rel_path, OP)?;
        if let Ok(existing_meta) = target_abs.symlink_metadata() {
            if !existing_meta.is_file() || redirects(&existing_meta) {
                let _ = fs::remove_file(&tmp_abs);
                return Err(AppError::new(ErrorCode::PathInvalid, OP));
            }
            clear_windows_readonly(&target_abs, &existing_meta)
                .and_then(|()| fs::remove_file(&target_abs))
                .map_err(map_install_fs_error(OP))?;
        }

        fs::rename(&tmp_abs, &target_abs).map_err(map_install_fs_error(OP))?;
        Ok(())
    }

    pub(crate) fn backup_profile_lockfile(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
    ) -> Result<Option<BackupFileMeta>, AppError> {
        const OP: &str = "backup_profile_lockfile";
        let dirs = self.verify_profile_dir(profile_id)?;
        let lockfile_abs = dirs.root.join("lockfile.json");
        let meta = match lockfile_abs.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(map_install_fs_error(OP)(e)),
        };
        if !meta.is_file() || redirects(&meta) {
            return Err(AppError::new(ErrorCode::PathInvalid, OP));
        }
        if meta.len() > MAX_LOCKFILE_BYTES {
            return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
        }

        let tx_dirs = self.prepare_install_tx_dirs(profile_id, tx_id)?;
        let backup_abs = tx_dirs.backup_dir.join("lockfile.json.bak");
        if let Ok(m) = backup_abs.symlink_metadata() {
            if !m.is_file() || redirects(&m) {
                return Err(AppError::new(ErrorCode::PathInvalid, OP));
            }
            let _ =
                clear_windows_readonly(&backup_abs, &m).and_then(|()| fs::remove_file(&backup_abs));
        }

        let mut src = open_file_no_follow(&lockfile_abs).map_err(map_install_fs_error(OP))?;
        let mut dst = open_create_new_no_follow(&backup_abs).map_err(map_install_fs_error(OP))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 16 * 1024];
        let mut total = 0u64;
        loop {
            let n = src.read(&mut buf).map_err(map_install_fs_error(OP))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            dst.write_all(&buf[..n]).map_err(map_install_fs_error(OP))?;
            total = total.saturating_add(n as u64);
        }
        dst.sync_all().map_err(map_install_fs_error(OP))?;
        Ok(Some(BackupFileMeta {
            rel_path: "backup/lockfile.json.bak".to_owned(),
            size_bytes: total,
            sha256: hex::encode(hasher.finalize()),
        }))
    }

    pub(crate) fn publish_profile_lockfile(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        bytes: &[u8],
    ) -> Result<(), AppError> {
        const OP: &str = "publish_profile_lockfile";
        if bytes.len() as u64 > MAX_LOCKFILE_BYTES {
            return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
        }
        let dirs = self.verify_profile_dir(profile_id)?;
        let tx_dirs = self.prepare_install_tx_dirs(profile_id, tx_id)?;
        let tmp_abs = tx_dirs.staged_dir.join("lockfile.json.tmp");
        if let Ok(m) = tmp_abs.symlink_metadata() {
            if !m.is_file() || redirects(&m) {
                return Err(AppError::new(ErrorCode::PathInvalid, OP));
            }
            let _ = clear_windows_readonly(&tmp_abs, &m).and_then(|()| fs::remove_file(&tmp_abs));
        }

        let mut dst = open_create_new_no_follow(&tmp_abs).map_err(map_install_fs_error(OP))?;
        dst.write_all(bytes).map_err(map_install_fs_error(OP))?;
        dst.sync_all().map_err(map_install_fs_error(OP))?;
        drop(dst);

        let target_abs = dirs.root.join("lockfile.json");
        if let Ok(m) = target_abs.symlink_metadata() {
            if !m.is_file() || redirects(&m) {
                let _ = fs::remove_file(&tmp_abs);
                return Err(AppError::new(ErrorCode::PathInvalid, OP));
            }
            clear_windows_readonly(&target_abs, &m).map_err(map_install_fs_error(OP))?;
        }
        fs::rename(&tmp_abs, &target_abs).map_err(map_install_fs_error(OP))?;
        Ok(())
    }

    pub(crate) fn restore_profile_lockfile(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
        had_previous: bool,
        backup_rel_path: Option<&str>,
        backup_sha256: Option<&str>,
    ) -> Result<(), AppError> {
        const OP: &str = "restore_profile_lockfile";
        let dirs = self.verify_profile_dir(profile_id)?;
        let target_abs = dirs.root.join("lockfile.json");
        if !had_previous {
            match target_abs.symlink_metadata() {
                Ok(m) => {
                    if !m.is_file() || redirects(&m) {
                        return Err(AppError::new(ErrorCode::PathInvalid, OP));
                    }
                    clear_windows_readonly(&target_abs, &m)
                        .and_then(|()| fs::remove_file(&target_abs))
                        .map_err(map_install_fs_error(OP))?;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(map_install_fs_error(OP)(e)),
            }
            return Ok(());
        }

        let rel =
            backup_rel_path.ok_or_else(|| AppError::new(ErrorCode::InstallStorageFailed, OP))?;
        let exp_sha =
            backup_sha256.ok_or_else(|| AppError::new(ErrorCode::InstallStorageFailed, OP))?;
        if rel != "backup/lockfile.json.bak" {
            return Err(AppError::new(ErrorCode::PathInvalid, OP));
        }
        let tx_dirs = self
            .verify_install_backup_and_ensure_staged_io(profile_id, tx_id)
            .map_err(map_install_fs_error(OP))?;
        let backup_abs = tx_dirs.backup_dir.join("lockfile.json.bak");
        let mut src = open_file_no_follow(&backup_abs).map_err(map_install_fs_error(OP))?;
        let mut bytes = Vec::new();
        Read::by_ref(&mut src)
            .take(MAX_LOCKFILE_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(map_install_fs_error(OP))?;
        if bytes.len() as u64 > MAX_LOCKFILE_BYTES {
            return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
        }
        let actual_sha = hex::encode(Sha256::digest(&bytes));
        if !actual_sha.eq_ignore_ascii_case(exp_sha) {
            return Err(AppError::new(ErrorCode::HashMismatch, OP));
        }
        self.publish_profile_lockfile(profile_id, tx_id, &bytes)
    }

    fn prepare_install_tx_dirs_io(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
    ) -> io::Result<InstallTxDirs> {
        let dirs = self
            .verify_profile_dir_io(profile_id)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let meta = ensure_real_dir(&dirs.root, "meta")?;
        let install_root = ensure_real_dir(&meta, "install")?;
        let tx_root = ensure_real_dir(&install_root, &tx_id.as_hyphenated())?;
        let backup_dir = ensure_real_dir(&tx_root, "backup")?;
        let staged_dir = ensure_real_dir(&tx_root, "staged")?;
        Ok(InstallTxDirs {
            tx_root,
            backup_dir,
            staged_dir,
        })
    }

    fn verify_install_tx_dirs_io(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
    ) -> io::Result<InstallTxDirs> {
        let dirs = self.verify_profile_dir_io(profile_id)?;
        let meta = verify_real_dir(&dirs.root, "meta")?;
        let install_root = verify_real_dir(&meta, "install")?;
        let tx_root = verify_real_dir(&install_root, &tx_id.as_hyphenated())?;
        let backup_dir = verify_real_dir(&tx_root, "backup")?;
        let staged_dir = verify_real_dir(&tx_root, "staged")?;
        Ok(InstallTxDirs {
            tx_root,
            backup_dir,
            staged_dir,
        })
    }

    fn verify_install_backup_and_ensure_staged_io(
        &self,
        profile_id: ProfileId,
        tx_id: InstallTransactionId,
    ) -> io::Result<InstallTxDirs> {
        let dirs = self.verify_profile_dir_io(profile_id)?;
        let meta = verify_real_dir(&dirs.root, "meta")?;
        let install_root = verify_real_dir(&meta, "install")?;
        let tx_root = verify_real_dir(&install_root, &tx_id.as_hyphenated())?;
        let backup_dir = verify_real_dir(&tx_root, "backup")?;
        let staged_dir = ensure_real_dir(&tx_root, "staged")?;
        Ok(InstallTxDirs {
            tx_root,
            backup_dir,
            staged_dir,
        })
    }

    fn resolve_existing_game_file_path(
        &self,
        profile_id: ProfileId,
        rel_path: &str,
        op: &'static str,
    ) -> Result<PathBuf, AppError> {
        let dirs = self.verify_profile_dir(profile_id)?;
        let segments = split_validated_rel_path(rel_path)?;
        let (filename, parent_segments) = segments
            .split_last()
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, op))?;
        let mut cur = dirs.game;
        for seg in parent_segments {
            cur = verify_real_dir(&cur, seg).map_err(map_install_fs_error(op))?;
        }
        let file_path = cur.join(filename);
        let meta = file_path
            .symlink_metadata()
            .map_err(map_install_fs_error(op))?;
        if !meta.is_file() || redirects(&meta) {
            return Err(AppError::new(ErrorCode::PathInvalid, op));
        }
        Ok(file_path)
    }

    fn resolve_game_file_path_for_create(
        &self,
        profile_id: ProfileId,
        rel_path: &str,
        op: &'static str,
    ) -> Result<PathBuf, AppError> {
        let dirs = self.verify_profile_dir(profile_id)?;
        let segments = split_validated_rel_path(rel_path)?;
        let (filename, parent_segments) = segments
            .split_last()
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, op))?;
        let mut cur = dirs.game;
        let datapack = parent_segments.first() == Some(&"saves");
        if datapack {
            let world = parent_segments
                .get(1)
                .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, op))?;
            self.verify_datapack_world(profile_id, world)?;
        }
        for (index, seg) in parent_segments.iter().enumerate() {
            cur = if datapack && index < 2 {
                verify_real_dir(&cur, seg)
            } else {
                ensure_real_dir(&cur, seg)
            }
            .map_err(map_install_fs_error(op))?;
        }
        Ok(cur.join(filename))
    }
}

fn open_or_create_cap_dir(dir: &CapDir, segment: &str) -> io::Result<CapDir> {
    match dir.open_dir_nofollow(segment) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match dir.create_dir(segment) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            dir.open_dir_nofollow(segment)
        }
        result => result,
    }
}

fn open_regular_cap_file(
    dir: &CapDir,
    name: &str,
    op: &'static str,
) -> Result<cap_std::fs::File, AppError> {
    let mut options = CapOpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    let file = dir
        .open_with(name, &options)
        .map_err(map_install_fs_error(op))?;
    if !file.metadata().map_err(map_install_fs_error(op))?.is_file() {
        return Err(AppError::new(ErrorCode::PathInvalid, op));
    }
    Ok(file)
}

fn same_file(
    left: &cap_std::fs::File,
    right: &cap_std::fs::File,
    op: &'static str,
) -> Result<bool, AppError> {
    use cap_fs_ext::MetadataExt;
    let left = left.metadata().map_err(map_install_fs_error(op))?;
    let right = right.metadata().map_err(map_install_fs_error(op))?;
    Ok(left.dev() == right.dev() && left.ino() == right.ino())
}

fn sha256_reader(source: &mut impl Read, op: &'static str) -> Result<String, AppError> {
    let mut hash = Sha256::new();
    let max = 128 * 1024 * 1024;
    let mut buffer = [0; 32 * 1024];
    let mut total = 0;
    loop {
        let count = source.read(&mut buffer).map_err(map_install_fs_error(op))?;
        if count == 0 {
            break;
        }
        total += count;
        if total > max {
            return Err(AppError::new(ErrorCode::LocalLimitExceeded, op));
        }
        hash.update(&buffer[..count]);
    }
    Ok(hex::encode(hash.finalize()))
}

/// Validates a staged ZIP/JAR file whenever it has a ZIP `PK` header against
/// Zip Slip, symlinks, encrypted entries, case collisions, file/dir collisions,
/// Windows reserved names, NTFS ADS, entry/depth/size limits, and zip-bomb
/// compression ratios.
pub(crate) fn validate_zip_archive_if_pk(
    file: &mut File,
    archive_bytes_len: u64,
    limits: &ArchiveSafetyLimits,
) -> Result<(), AppError> {
    validate_zip_archive(file, archive_bytes_len, limits, None)
}

fn validate_zip_archive(
    file: &mut File,
    archive_bytes_len: u64,
    limits: &ArchiveSafetyLimits,
    cancel: Option<&CancellationToken>,
) -> Result<(), AppError> {
    check_zip_entries(file, archive_bytes_len, limits, cancel, |_, _| Ok(()))
}

pub(crate) fn check_zip_entries(
    file: &mut (impl Read + Seek),
    archive_bytes_len: u64,
    limits: &ArchiveSafetyLimits,
    cancel: Option<&CancellationToken>,
    mut visit: impl FnMut(&str, &[u8]) -> Result<(), AppError>,
) -> Result<(), AppError> {
    const OP: &str = "validate_zip_archive";
    file.seek(SeekFrom::Start(0))
        .map_err(map_install_fs_error(OP))?;
    let mut sig = [0u8; 4];
    let read = file.read(&mut sig).map_err(map_install_fs_error(OP))?;
    file.seek(SeekFrom::Start(0))
        .map_err(map_install_fs_error(OP))?;
    if read < 2 || &sig[..2] != b"PK" {
        return Ok(());
    }

    let mut zip = ZipIterable::try_new(file, Config::default())
        .map_err(|_| AppError::new(ErrorCode::UnsafeArchive, OP))?
        .enforce_header_consistency(true);
    if zip.len() > limits.max_entries {
        return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
    }

    let mut seen_folded = HashSet::new();
    let mut file_paths_folded = HashSet::new();
    let mut dir_paths_folded = HashSet::new();
    let mut declared_total = 0u64;
    let mut actual_total = 0u64;
    let entries = zip
        .files()
        .map_err(|_| AppError::new(ErrorCode::UnsafeArchive, OP))?;

    while let Some(entry) = entries.next() {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::new(ErrorCode::ProviderCancelled, OP));
        }
        let entry = entry.map_err(|_| AppError::new(ErrorCode::UnsafeArchive, OP))?;
        let raw_name = entry
            .name()
            .map_err(|_| AppError::new(ErrorCode::UnsafeArchive, OP))?
            .into_owned();
        let is_dir = entry.is_dir();

        if entry.is_symlink() || entry.encrypted() {
            return Err(AppError::new(ErrorCode::UnsafeArchive, OP));
        }

        let (norm_path, parts) = validate_archive_entry_path(&raw_name, is_dir, limits)?;
        let folded = norm_path.to_lowercase();
        if !seen_folded.insert(folded.clone()) {
            return Err(AppError::new(ErrorCode::UnsafeArchive, OP));
        }

        // Reject file-vs-directory collisions at any ancestor prefix.
        let mut prefix = String::new();
        for (idx, part) in parts.iter().enumerate() {
            if idx > 0 {
                prefix.push('/');
            }
            prefix.push_str(&part.to_lowercase());
            let is_last = idx + 1 == parts.len();
            if !is_last || is_dir {
                if file_paths_folded.contains(&prefix) {
                    return Err(AppError::new(ErrorCode::UnsafeArchive, OP));
                }
                dir_paths_folded.insert(prefix.clone());
            } else {
                if dir_paths_folded.contains(&prefix) {
                    return Err(AppError::new(ErrorCode::UnsafeArchive, OP));
                }
                file_paths_folded.insert(prefix.clone());
            }
        }

        let entry_size = entry.size();
        if entry_size > limits.max_entry_bytes {
            return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
        }
        declared_total = declared_total
            .checked_add(entry_size)
            .filter(|t| *t <= limits.max_total_uncompressed_bytes)
            .ok_or_else(|| AppError::new(ErrorCode::LocalLimitExceeded, OP))?;

        if is_dir {
            continue;
        }

        let compressed = entry.compressed_size();
        if entry_size > limits.compression_ratio_threshold_bytes
            && (compressed == 0 || entry_size / compressed.max(1) > limits.max_compression_ratio)
        {
            return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
        }

        // Stream-check actual uncompressed size for every file entry and enforce
        // both per-entry and aggregate archive compression ratio limits.
        let mut reader = entry
            .with_reader(entries.reader_mut(), ZipReadOptions::default())
            .map_err(|_| AppError::new(ErrorCode::UnsafeArchive, OP))?;
        let mut actual_entry = 0u64;
        let mut chunk = [0u8; 16 * 1024];
        loop {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err(AppError::new(ErrorCode::ProviderCancelled, OP));
            }
            let n = reader
                .read(&mut chunk)
                .map_err(|_| AppError::new(ErrorCode::UnsafeArchive, OP))?;
            if n == 0 {
                break;
            }
            actual_entry = actual_entry.saturating_add(n as u64);
            actual_total = actual_total.saturating_add(n as u64);
            if actual_entry > entry_size
                || actual_entry > limits.max_entry_bytes
                || actual_total > limits.max_total_uncompressed_bytes
                || (actual_entry > limits.compression_ratio_threshold_bytes
                    && (compressed == 0
                        || actual_entry / compressed.max(1) > limits.max_compression_ratio))
                || (actual_total > limits.compression_ratio_threshold_bytes
                    && (archive_bytes_len == 0
                        || actual_total / archive_bytes_len.max(1) > limits.max_compression_ratio))
            {
                return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
            }
            visit(&raw_name, &chunk[..n])?;
        }
        if actual_entry != entry_size {
            return Err(AppError::new(ErrorCode::UnsafeArchive, OP));
        }
    }

    Ok(())
}

/// Safely extracts a validated ZIP archive into a pre-verified empty staging
/// subdirectory without following symlinks, junctions, or reparse points.
#[allow(dead_code)]
pub(crate) fn safe_extract_zip_to_staging(
    file: &mut File,
    archive_bytes_len: u64,
    staging_target_dir: &Path,
    limits: &ArchiveSafetyLimits,
) -> Result<u64, AppError> {
    const OP: &str = "extract_zip_staging";
    let dir_meta = staging_target_dir
        .symlink_metadata()
        .map_err(map_install_fs_error(OP))?;
    if !dir_meta.is_dir() || redirects(&dir_meta) {
        return Err(AppError::new(ErrorCode::PathInvalid, OP));
    }

    // Pass 1: validate entire archive metadata & bomb limits before creating files.
    validate_zip_archive_if_pk(file, archive_bytes_len, limits)?;

    file.seek(SeekFrom::Start(0))
        .map_err(map_install_fs_error(OP))?;
    let mut sig = [0u8; 4];
    let read = file.read(&mut sig).map_err(map_install_fs_error(OP))?;
    file.seek(SeekFrom::Start(0))
        .map_err(map_install_fs_error(OP))?;
    if read < 2 || &sig[..2] != b"PK" {
        return Err(AppError::new(ErrorCode::UnsafeArchive, OP));
    }

    let mut zip = ZipIterable::try_new(file, Config::default())
        .map_err(|_| AppError::new(ErrorCode::UnsafeArchive, OP))?
        .enforce_header_consistency(true);
    let entries = zip
        .files()
        .map_err(|_| AppError::new(ErrorCode::UnsafeArchive, OP))?;
    let mut extracted_total = 0u64;

    while let Some(entry) = entries.next() {
        let entry = entry.map_err(|_| AppError::new(ErrorCode::UnsafeArchive, OP))?;
        let raw_name = entry
            .name()
            .map_err(|_| AppError::new(ErrorCode::UnsafeArchive, OP))?
            .into_owned();
        let is_dir = entry.is_dir();
        let (_, parts) = validate_archive_entry_path(&raw_name, is_dir, limits)?;
        if is_dir {
            let mut cur = staging_target_dir.to_path_buf();
            for part in &parts {
                cur = ensure_real_dir(&cur, part).map_err(map_install_fs_error(OP))?;
            }
            continue;
        }
        let (filename, parent_parts) = parts
            .split_last()
            .ok_or_else(|| AppError::new(ErrorCode::UnsafeArchive, OP))?;
        let mut cur = staging_target_dir.to_path_buf();
        for part in parent_parts {
            cur = ensure_real_dir(&cur, part).map_err(map_install_fs_error(OP))?;
        }
        let out_path = cur.join(filename);
        let mut out_file =
            open_create_new_no_follow(&out_path).map_err(map_install_fs_error(OP))?;
        let entry_limit = entry.size().min(limits.max_entry_bytes);
        let mut reader = entry
            .with_reader(entries.reader_mut(), ZipReadOptions::default())
            .map_err(|_| AppError::new(ErrorCode::UnsafeArchive, OP))?;
        let mut buf = [0u8; 16 * 1024];
        let mut written_entry = 0u64;
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|_| AppError::new(ErrorCode::UnsafeArchive, OP))?;
            if n == 0 {
                break;
            }
            written_entry = written_entry.saturating_add(n as u64);
            extracted_total = extracted_total.saturating_add(n as u64);
            if written_entry > entry_limit || extracted_total > limits.max_total_uncompressed_bytes
            {
                return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
            }
            out_file
                .write_all(&buf[..n])
                .map_err(map_install_fs_error(OP))?;
        }
        out_file.sync_all().map_err(map_install_fs_error(OP))?;
    }

    Ok(extracted_total)
}

fn split_validated_rel_path(rel_path: &str) -> Result<Vec<&str>, AppError> {
    if rel_path.is_empty()
        || rel_path.starts_with('/')
        || rel_path.ends_with('/')
        || rel_path.contains('\\')
        || rel_path.contains("//")
        || rel_path.chars().any(char::is_control)
    {
        return Err(AppError::new(ErrorCode::PathInvalid, "validate_rel_path"));
    }
    let parts: Vec<&str> = rel_path.split('/').collect();
    if parts.iter().any(|p| !is_safe_path_component(p)) {
        return Err(AppError::new(ErrorCode::PathInvalid, "validate_rel_path"));
    }
    Ok(parts)
}

fn open_create_new_no_follow(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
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
            "created entry is not a regular file or is a reparse point",
        ));
    }
    Ok(file)
}

fn inspect_regular_file_no_follow(
    path: &Path,
    op: &'static str,
) -> Result<InspectedFileState, AppError> {
    let meta = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(InspectedFileState::Missing),
        Err(e) => return Err(map_install_fs_error(op)(e)),
    };
    if !meta.is_file() || redirects(&meta) {
        return Err(AppError::new(ErrorCode::PathInvalid, op));
    }
    let mut file = open_file_no_follow(path).map_err(map_install_fs_error(op))?;
    let mut h256 = Sha256::new();
    let mut h1 = Sha1::new();
    let mut h512 = Sha512::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(map_install_fs_error(op))?;
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        h256.update(slice);
        h1.update(slice);
        h512.update(slice);
        total = total.saturating_add(n as u64);
    }
    Ok(InspectedFileState::Present {
        size_bytes: total,
        sha256: hex::encode(h256.finalize()),
        sha1: hex::encode(h1.finalize()),
        sha512: hex::encode(h512.finalize()),
    })
}

fn map_install_fs_error(op: &'static str) -> impl FnOnce(io::Error) -> AppError {
    move |error| {
        if is_disk_full_error(&error) {
            AppError::new(ErrorCode::DiskFull, op)
        } else if error.kind() == io::ErrorKind::InvalidInput
            || error.kind() == io::ErrorKind::PermissionDenied
        {
            AppError::new(ErrorCode::PathInvalid, op)
        } else {
            AppError::new(ErrorCode::InstallStorageFailed, op)
        }
    }
}
