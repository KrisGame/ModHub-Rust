use std::io;

use serde::Serialize;

use super::{AppPaths, CapDir, DirExt, is_safe_path_component};
use crate::error::{AppError, ErrorCode};
use modhub::profiles::ProfileId;

const MAX_SAVES_ENTRIES: usize = 1_024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorldStatus {
    Valid,
    Unknown,
    Unavailable,
}

#[derive(Debug, Serialize)]
pub(crate) struct WorldEntry {
    pub(crate) name: String,
    pub(crate) status: WorldStatus,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct ProfileWorlds {
    pub(crate) worlds: Vec<WorldEntry>,
    pub(crate) truncated: bool,
    pub(crate) unavailable: bool,
}

impl AppPaths {
    pub(crate) fn list_profile_worlds(&self, id: ProfileId) -> Result<ProfileWorlds, AppError> {
        let game = self.open_verified_profile_game_dir(id)?;
        let mut result = ProfileWorlds::default();
        let saves = match game.open_dir_nofollow("saves") {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(result),
            Err(_) => {
                result.unavailable = true;
                return Ok(result);
            }
        };
        let entries = match saves.entries() {
            Ok(entries) => entries,
            Err(_) => {
                result.unavailable = true;
                return Ok(result);
            }
        };
        for (index, entry) in entries.enumerate() {
            if index >= MAX_SAVES_ENTRIES {
                result.truncated = true;
                break;
            }
            let Ok(entry) = entry else {
                result.unavailable = true;
                continue;
            };
            let Ok(name) = entry.file_name().into_string() else {
                result.unavailable = true;
                continue;
            };
            let status = if is_safe_path_component(&name) {
                world_status(&saves, &name)
            } else {
                WorldStatus::Unavailable
            };
            result.worlds.push(WorldEntry { name, status });
        }
        result
            .worlds
            .sort_by(|left, right| left.name.cmp(&right.name));
        Ok(result)
    }

    pub(crate) fn verify_datapack_world(&self, id: ProfileId, world: &str) -> Result<(), AppError> {
        const OP: &str = "verify_datapack_world";
        if !is_safe_path_component(world) {
            return Err(AppError::new(ErrorCode::PathInvalid, OP));
        }
        let game = self.open_verified_profile_game_dir(id)?;
        let saves = game
            .open_dir_nofollow("saves")
            .map_err(|_| AppError::new(ErrorCode::PathInvalid, OP))?;
        if world_status(&saves, world) != WorldStatus::Valid {
            return Err(AppError::new(ErrorCode::PathInvalid, OP));
        }
        Ok(())
    }
}

fn world_status(saves: &CapDir, name: &str) -> WorldStatus {
    let world = match saves.open_dir_nofollow(name) {
        Ok(dir) => dir,
        Err(_) => {
            return match saves.symlink_metadata(name) {
                Ok(meta) if meta.is_file() => WorldStatus::Unknown,
                _ => WorldStatus::Unavailable,
            };
        }
    };
    match world.symlink_metadata("level.dat") {
        Ok(meta) if meta.is_file() && meta.len() > 0 => WorldStatus::Valid,
        Ok(meta) if meta.is_symlink() => WorldStatus::Unavailable,
        Ok(_) => WorldStatus::Unknown,
        Err(error) if error.kind() == io::ErrorKind::NotFound => WorldStatus::Unknown,
        Err(_) => WorldStatus::Unavailable,
    }
}
