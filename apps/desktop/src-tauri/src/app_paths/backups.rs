//! Verified, no-follow safety backups of `saves/`, `config/`, and
//! `lockfile.json` before profile environment migration (§12.4, PROF-05,
//! BACKUP-01–02).

use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

use modhub::profiles::{ProfileId, ProfileLoader};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    AppPaths, MAX_CLONE_BYTES, MAX_CLONE_DEPTH, MAX_CLONE_ENTRIES, clear_windows_readonly,
    ensure_real_dir, is_disk_full_error, open_file_no_follow, redirects, remove_dir_no_follow,
    validate_single_segment, verify_real_dir,
};
use crate::error::{AppError, ErrorCode};

pub(crate) const BACKUP_MANIFEST_SCHEMA_VERSION: u32 = 1;
const BACKUP_SUBDIRS: [&str; 2] = ["saves", "config"];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct BackupEnvironment {
    pub(crate) game_version: String,
    pub(crate) loader: ProfileLoader,
    pub(crate) loader_version: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct BackupFileEntry {
    pub(crate) relative_path: String,
    pub(crate) size_bytes: u64,
    pub(crate) sha256: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ProfileBackupManifest {
    pub(crate) schema_version: u32,
    pub(crate) backup_id: Uuid,
    pub(crate) profile_id: ProfileId,
    pub(crate) profile_revision: Uuid,
    pub(crate) reason: String,
    pub(crate) created_at: String,
    pub(crate) source_environment: BackupEnvironment,
    pub(crate) target_environment: Option<BackupEnvironment>,
    pub(crate) world_compatibility_guaranteed: bool,
    pub(crate) files: Vec<BackupFileEntry>,
    pub(crate) total_bytes: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct CreatedProfileBackup {
    pub(crate) backup_id: Uuid,
    pub(crate) manifest_rel_path: String,
    pub(crate) manifest_sha256: String,
    pub(crate) file_count: usize,
    pub(crate) total_bytes: u64,
}

#[derive(Default)]
struct BackupBudget {
    entries: usize,
    bytes: u64,
}

impl AppPaths {
    /// Estimates the disk space required to back up `game/saves`, `game/config`,
    /// and `lockfile.json` without following symlinks or reparse points.
    pub(crate) fn estimate_migration_backup_bytes(&self, id: ProfileId) -> Result<u64, AppError> {
        const OP: &str = "estimate_migration_backup";
        let dirs = self.verify_profile_dir(id)?;
        let mut budget = BackupBudget::default();
        let mut total = 0u64;

        let lock_path = dirs.root.join("lockfile.json");
        if let Ok(meta) = lock_path.symlink_metadata() {
            if !meta.is_file() || redirects(&meta) {
                return Err(AppError::new(ErrorCode::PathInvalid, OP));
            }
            total = total.saturating_add(meta.len());
            if total > MAX_CLONE_BYTES {
                return Err(AppError::new(ErrorCode::PathInvalid, OP));
            }
        }

        for sub in BACKUP_SUBDIRS {
            let src = dirs.game.join(sub);
            match src.symlink_metadata() {
                Ok(_) => {
                    let verified_sub =
                        verify_real_dir(&dirs.game, sub).map_err(|e| map_backup_io_error(e, OP))?;
                    measure_dir_no_follow(&verified_sub, 0, &mut budget, &mut total)
                        .map_err(|err| map_backup_io_error(err, OP))?;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(map_backup_io_error(err, OP)),
            }
        }
        Ok(total)
    }

    /// Creates a verified, no-follow pre-migration safety backup of `saves/`,
    /// `config/`, and `lockfile.json` under `profiles/<uuid>/meta/backups/<backup_id>/`.
    /// Never modifies `game/saves/` or `game/config/`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_profile_safety_backup(
        &self,
        id: ProfileId,
        backup_id: Uuid,
        profile_revision: Uuid,
        reason: &str,
        created_at: &str,
        source_environment: BackupEnvironment,
        target_environment: Option<BackupEnvironment>,
    ) -> Result<CreatedProfileBackup, AppError> {
        const OP: &str = "create_profile_safety_backup";
        let dirs = self.verify_profile_dir(id)?;
        let backup_id_str = backup_id.hyphenated().to_string();
        validate_single_segment(&backup_id_str)
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, OP))?;

        let meta_dir =
            verify_real_dir(&dirs.root, "meta").map_err(|e| map_backup_io_error(e, OP))?;
        let backups_dir =
            ensure_real_dir(&meta_dir, "backups").map_err(|e| map_backup_io_error(e, OP))?;
        let backup_dir = ensure_real_dir(&backups_dir, &backup_id_str)
            .map_err(|e| map_backup_io_error(e, OP))?;
        let files_dir = ensure_real_dir(&backup_dir, "files").map_err(|e| {
            let _ = remove_dir_no_follow(&backup_dir, 0);
            map_backup_io_error(e, OP)
        })?;

        let result = (|| -> Result<CreatedProfileBackup, AppError> {
            let mut budget = BackupBudget::default();
            let mut files = Vec::new();

            let lock_path = dirs.root.join("lockfile.json");
            match lock_path.symlink_metadata() {
                Ok(meta) => {
                    if !meta.is_file() || redirects(&meta) {
                        return Err(AppError::new(ErrorCode::PathInvalid, OP));
                    }
                    let dst_lock = files_dir.join("lockfile.json");
                    let (size_bytes, sha256) =
                        copy_file_verified(&lock_path, &dst_lock, &mut budget)
                            .map_err(|e| map_backup_io_error(e, OP))?;
                    files.push(BackupFileEntry {
                        relative_path: "lockfile.json".to_owned(),
                        size_bytes,
                        sha256,
                    });
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(map_backup_io_error(err, OP)),
            }

            let game_dst =
                ensure_real_dir(&files_dir, "game").map_err(|e| map_backup_io_error(e, OP))?;
            for sub in BACKUP_SUBDIRS {
                let src = dirs.game.join(sub);
                match src.symlink_metadata() {
                    Ok(meta) => {
                        if !meta.is_dir() || redirects(&meta) {
                            return Err(AppError::new(ErrorCode::PathInvalid, OP));
                        }
                        let dst = ensure_real_dir(&game_dst, sub)
                            .map_err(|e| map_backup_io_error(e, OP))?;
                        copy_backup_dir_no_follow(
                            &src,
                            &dst,
                            &format!("game/{sub}"),
                            0,
                            &mut budget,
                            &mut files,
                        )
                        .map_err(|e| map_backup_io_error(e, OP))?;
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(map_backup_io_error(err, OP)),
                }
            }

            files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
            let total_bytes = files
                .iter()
                .fold(0u64, |acc, f| acc.saturating_add(f.size_bytes));
            let file_count = files.len();

            let manifest = ProfileBackupManifest {
                schema_version: BACKUP_MANIFEST_SCHEMA_VERSION,
                backup_id,
                profile_id: id,
                profile_revision,
                reason: reason.to_owned(),
                created_at: created_at.to_owned(),
                source_environment,
                target_environment,
                world_compatibility_guaranteed: false,
                files,
                total_bytes,
            };
            let manifest_bytes = serde_json::to_vec_pretty(&manifest)
                .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))?;
            let manifest_sha256 = hex::encode(Sha256::digest(&manifest_bytes));

            let tmp_manifest = backup_dir.join("manifest.json.tmp");
            let final_manifest = backup_dir.join("manifest.json");
            {
                let mut f = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&tmp_manifest)
                    .map_err(|e| map_backup_io_error(e, OP))?;
                f.write_all(&manifest_bytes)
                    .and_then(|()| f.sync_all())
                    .map_err(|e| map_backup_io_error(e, OP))?;
            }
            fs::rename(&tmp_manifest, &final_manifest).map_err(|e| map_backup_io_error(e, OP))?;

            let rel = format!("meta/backups/{backup_id_str}/manifest.json");
            self.verify_profile_backup(id, &rel, &manifest_sha256)?;

            Ok(CreatedProfileBackup {
                backup_id,
                manifest_rel_path: rel,
                manifest_sha256,
                file_count,
                total_bytes,
            })
        })();

        if result.is_err() {
            let _ = remove_dir_no_follow(&backup_dir, 0);
        }
        result
    }

    pub(crate) fn verify_profile_backup(
        &self,
        id: ProfileId,
        manifest_rel_path: &str,
        expected_manifest_sha256: &str,
    ) -> Result<ProfileBackupManifest, AppError> {
        const OP: &str = "verify_profile_backup";
        let dirs = self.verify_profile_dir(id)?;
        let rest = manifest_rel_path
            .strip_prefix("meta/backups/")
            .and_then(|s| s.strip_suffix("/manifest.json"))
            .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, OP))?;
        validate_single_segment(rest).map_err(|_| AppError::new(ErrorCode::PathInvalid, OP))?;

        let meta_dir =
            verify_real_dir(&dirs.root, "meta").map_err(|e| map_backup_io_error(e, OP))?;
        let backups_dir =
            verify_real_dir(&meta_dir, "backups").map_err(|e| map_backup_io_error(e, OP))?;
        let backup_dir =
            verify_real_dir(&backups_dir, rest).map_err(|e| map_backup_io_error(e, OP))?;

        let manifest_path = backup_dir.join("manifest.json");
        let mut manifest_file =
            open_file_no_follow(&manifest_path).map_err(|e| map_backup_io_error(e, OP))?;
        let mut manifest_bytes = Vec::new();
        std::io::Read::by_ref(&mut manifest_file)
            .take(4 * 1024 * 1024)
            .read_to_end(&mut manifest_bytes)
            .map_err(|e| map_backup_io_error(e, OP))?;
        let actual_manifest_sha = hex::encode(Sha256::digest(&manifest_bytes));
        if !actual_manifest_sha.eq_ignore_ascii_case(expected_manifest_sha256) {
            return Err(AppError::new(ErrorCode::HashMismatch, OP));
        }

        let manifest: ProfileBackupManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|_| AppError::new(ErrorCode::InstallStorageFailed, OP))?;
        if manifest.schema_version != BACKUP_MANIFEST_SCHEMA_VERSION || manifest.profile_id != id {
            return Err(AppError::new(ErrorCode::InstallStorageFailed, OP));
        }

        let files_dir =
            verify_real_dir(&backup_dir, "files").map_err(|e| map_backup_io_error(e, OP))?;
        for entry in &manifest.files {
            let mut cur = files_dir.clone();
            let segments: Vec<&str> = entry.relative_path.split('/').collect();
            let (filename, parents) = segments
                .split_last()
                .ok_or_else(|| AppError::new(ErrorCode::PathInvalid, OP))?;
            for seg in parents {
                validate_single_segment(seg)
                    .map_err(|_| AppError::new(ErrorCode::PathInvalid, OP))?;
                cur = verify_real_dir(&cur, seg).map_err(|e| map_backup_io_error(e, OP))?;
            }
            validate_single_segment(filename)
                .map_err(|_| AppError::new(ErrorCode::PathInvalid, OP))?;
            let path = cur.join(filename);
            let mut f = open_file_no_follow(&path).map_err(|e| map_backup_io_error(e, OP))?;
            let (sz, sha) = sha256_file(&mut f).map_err(|e| map_backup_io_error(e, OP))?;
            if sz != entry.size_bytes || !sha.eq_ignore_ascii_case(&entry.sha256) {
                return Err(AppError::new(ErrorCode::HashMismatch, OP));
            }
        }
        Ok(manifest)
    }

    #[allow(dead_code)]
    pub(crate) fn remove_profile_backup_dir(
        &self,
        id: ProfileId,
        backup_id: Uuid,
    ) -> Result<(), AppError> {
        const OP: &str = "remove_profile_backup";
        let dirs = self.verify_profile_dir(id)?;
        let backup_id_str = backup_id.hyphenated().to_string();
        validate_single_segment(&backup_id_str)
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, OP))?;
        let meta_dir = match verify_real_dir(&dirs.root, "meta") {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(map_backup_io_error(e, OP)),
        };
        let backups_dir = match verify_real_dir(&meta_dir, "backups") {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(map_backup_io_error(e, OP)),
        };
        let target = backups_dir.join(&backup_id_str);
        match target.symlink_metadata() {
            Ok(meta) => {
                if redirects(&meta) || !meta.is_dir() {
                    clear_windows_readonly(&target, &meta)
                        .and_then(|()| fs::remove_file(&target))
                        .map_err(|e| map_backup_io_error(e, OP))?;
                } else {
                    remove_dir_no_follow(&target, 0).map_err(|e| map_backup_io_error(e, OP))?;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(map_backup_io_error(e, OP)),
        }
        Ok(())
    }
}

fn measure_dir_no_follow(
    src: &Path,
    depth: usize,
    budget: &mut BackupBudget,
    total: &mut u64,
) -> io::Result<()> {
    if depth > MAX_CLONE_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "backup nesting limit exceeded",
        ));
    }
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        budget.entries = budget.entries.saturating_add(1);
        if budget.entries > MAX_CLONE_ENTRIES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "backup entry count limit exceeded",
            ));
        }
        let path = entry.path();
        let info = path.symlink_metadata()?;
        if redirects(&info) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "symlink or reparse point inside profile backup subtree",
            ));
        }
        if info.is_dir() {
            let name = entry.file_name();
            let name_str = name.to_str().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "non-utf8 entry in backup")
            })?;
            validate_single_segment(name_str).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "unsafe backup segment")
            })?;
            let verified_sub = verify_real_dir(src, name_str)?;
            measure_dir_no_follow(&verified_sub, depth + 1, budget, total)?;
        } else if info.is_file() {
            *total = total.saturating_add(info.len());
            if *total > MAX_CLONE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "backup size limit exceeded",
                ));
            }
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported filesystem entry in profile",
            ));
        }
    }
    Ok(())
}

fn copy_backup_dir_no_follow(
    src: &Path,
    dst: &Path,
    rel_prefix: &str,
    depth: usize,
    budget: &mut BackupBudget,
    files: &mut Vec<BackupFileEntry>,
) -> io::Result<()> {
    if depth > MAX_CLONE_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "backup nesting limit exceeded",
        ));
    }
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        budget.entries = budget.entries.saturating_add(1);
        if budget.entries > MAX_CLONE_ENTRIES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "backup entry count limit exceeded",
            ));
        }
        let name = entry.file_name();
        let name_str = name.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "non-utf8 entry in backup")
        })?;
        validate_single_segment(name_str)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "unsafe backup segment"))?;
        let src_path = entry.path();
        let info = src_path.symlink_metadata()?;
        if redirects(&info) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "symlink or reparse point inside profile backup subtree",
            ));
        }
        let dst_path = dst.join(&name);
        let rel = format!("{rel_prefix}/{name_str}");
        if info.is_dir() {
            let verified_sub = verify_real_dir(src, name_str)?;
            let next_dst = ensure_real_dir(dst, name_str)?;
            copy_backup_dir_no_follow(&verified_sub, &next_dst, &rel, depth + 1, budget, files)?;
        } else if info.is_file() {
            let (size_bytes, sha256) = copy_file_verified(&src_path, &dst_path, budget)?;
            files.push(BackupFileEntry {
                relative_path: rel,
                size_bytes,
                sha256,
            });
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported filesystem entry in profile",
            ));
        }
    }
    Ok(())
}

fn copy_file_verified(
    src: &Path,
    dst: &Path,
    budget: &mut BackupBudget,
) -> io::Result<(u64, String)> {
    let mut src_file = open_file_no_follow(src)?;
    let remaining = MAX_CLONE_BYTES.saturating_sub(budget.bytes);
    let mut dst_file = OpenOptions::new().write(true).create_new(true).open(dst)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut copied = 0u64;
    loop {
        let n = src_file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        copied = copied.saturating_add(n as u64);
        if copied > remaining {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "backup size limit exceeded",
            ));
        }
        hasher.update(&buf[..n]);
        dst_file.write_all(&buf[..n])?;
    }
    dst_file.sync_all()?;
    budget.bytes = budget.bytes.saturating_add(copied);
    Ok((copied, hex::encode(hasher.finalize())))
}

fn sha256_file(file: &mut fs::File) -> io::Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        hasher.update(&buf[..n]);
    }
    Ok((total, hex::encode(hasher.finalize())))
}

fn map_backup_io_error(error: io::Error, op: &'static str) -> AppError {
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
