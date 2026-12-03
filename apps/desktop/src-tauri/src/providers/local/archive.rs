use std::{
    collections::{BTreeMap, HashSet},
    io::{Read, Seek, SeekFrom},
};
use zip::{ZipReadOptions, read::Config, unstable::read::ZipIterable};

use super::*;

pub(super) const ARCHIVE_LIMIT: u64 = 128 * 1024 * 1024;
pub(super) const ENTRY_LIMIT: usize = 8192;
pub(super) const METADATA_LIMIT: u64 = 128 * 1024;
const DECLARED_LIMIT: u64 = 512 * 1024 * 1024;
const DESCRIPTORS: &[&str] = &[
    "fabric.mod.json",
    "quilt.mod.json",
    "META-INF/mods.toml",
    "META-INF/neoforge.mods.toml",
    "pack.mcmeta",
];

#[derive(Default)]
pub(super) struct Archive {
    pub descriptors: BTreeMap<String, Vec<u8>>,
    pub resource_pack: bool,
    pub data_pack: bool,
    pub shaders: bool,
}

pub(super) fn check_cancel(cancel: &CancellationToken) -> Result<(), SourceError> {
    if cancel.is_cancelled() {
        Err(SourceError::Cancelled)
    } else {
        Ok(())
    }
}

pub(super) fn safe_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|c| c.is_control() || "/\\:*?<>|\"".contains(c))
        && !matches!(
            name.split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase()
                .as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        )
}

pub(super) fn inspect(
    file: &mut impl ReadSeek,
    cancel: &CancellationToken,
) -> Result<Archive, SourceError> {
    check_cancel(cancel)?;
    let mut signature = [0; 4];
    let count = file.read(&mut signature).map_err(io_error)?;
    file.seek(SeekFrom::Start(0)).map_err(io_error)?;
    if count < 2 || &signature[..2] != b"PK" {
        return Ok(Archive::default());
    }
    let mut zip = ZipIterable::try_new(file, Config::default())
        .map_err(zip_error)?
        .enforce_header_consistency(true);
    if zip.len() > ENTRY_LIMIT {
        return Err(SourceError::LocalLimitExceeded);
    }
    let mut archive = Archive::default();
    let mut names = HashSet::new();
    let mut declared = 0u64;
    let entries = zip.files().map_err(zip_error)?;
    while let Some(entry) = entries.next() {
        check_cancel(cancel)?;
        let entry = entry.map_err(zip_error)?;
        let name = entry.name().map_err(zip_error)?.into_owned();
        let path = name.strip_suffix('/').unwrap_or(&name);
        if path.len() > 1024 || path.split('/').count() > 32 {
            return Err(SourceError::LocalLimitExceeded);
        }
        if !path.split('/').all(safe_component)
            || entry.is_symlink()
            || entry.encrypted()
            || !names.insert(path.to_ascii_lowercase())
        {
            return Err(SourceError::UnsafeArchive);
        }
        declared = declared
            .checked_add(entry.size())
            .filter(|size| *size <= DECLARED_LIMIT)
            .ok_or(SourceError::LocalLimitExceeded)?;
        if entry.is_dir() {
            continue;
        }
        archive.resource_pack |= path.starts_with("assets/");
        archive.data_pack |= path.starts_with("data/");
        archive.shaders |= path
            .strip_prefix("shaders/")
            .is_some_and(|name| name.ends_with(".vsh") || name.ends_with(".fsh"));
        if DESCRIPTORS.contains(&path) {
            if entry.size() > METADATA_LIMIT {
                return Err(SourceError::LocalLimitExceeded);
            }
            let mut descriptor = entry
                .with_reader(entries.reader_mut(), ZipReadOptions::default())
                .map_err(zip_error)?;
            let mut bytes = Vec::new();
            let mut chunk = [0; 8192];
            loop {
                check_cancel(cancel)?;
                let read = descriptor
                    .read(&mut chunk)
                    .map_err(|_| SourceError::InvalidResponse)?;
                if read == 0 {
                    break;
                }
                if (bytes.len() + read) as u64 > METADATA_LIMIT {
                    return Err(SourceError::LocalLimitExceeded);
                }
                bytes.extend_from_slice(&chunk[..read]);
            }
            if bytes.len() as u64 != descriptor.size() {
                return Err(SourceError::InvalidResponse);
            }
            archive.descriptors.insert(name, bytes);
        }
    }
    Ok(archive)
}

pub(super) trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

pub(super) fn io_error(error: std::io::Error) -> SourceError {
    match error.kind() {
        std::io::ErrorKind::NotFound => SourceError::NotFound,
        std::io::ErrorKind::PermissionDenied => SourceError::Forbidden,
        _ => SourceError::LocalReadFailed,
    }
}

fn zip_error(error: zip::result::ZipError) -> SourceError {
    match error {
        zip::result::ZipError::Io(error) if error.kind() != std::io::ErrorKind::UnexpectedEof => {
            io_error(error)
        }
        _ => SourceError::InvalidResponse,
    }
}
