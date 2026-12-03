use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};

use tauri::{Manager, Runtime};

use crate::error::{AppError, ErrorCode};

#[derive(Clone)]
pub(crate) struct AppPaths {
    root: PathBuf,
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

    fn prepare(&self) -> io::Result<PathBuf> {
        fs::create_dir_all(&self.root)?;
        let data = self.root.canonicalize()?.join("data");
        match fs::create_dir(&data) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let info = data.symlink_metadata()?;
        if !info.is_dir() || redirects(&info) {
            return Err(io::Error::other("invalid application data directory"));
        }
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

    #[cfg(test)]
    pub(crate) fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    #[cfg(test)]
    pub(crate) fn database(&self) -> PathBuf {
        self.data().join("modhub.db")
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
