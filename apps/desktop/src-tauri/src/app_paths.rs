use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use modhub::profiles::ProfileId;
use tauri::{Manager, Runtime};

use crate::error::{AppError, ErrorCode};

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
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) root: PathBuf,
    pub(crate) game: PathBuf,
    #[allow(dead_code)]
    pub(crate) meta: PathBuf,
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
