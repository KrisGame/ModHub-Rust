use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::error::{AppError, ErrorCode};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    pub(crate) theme: Theme,
}

pub(crate) struct SettingsService<'a> {
    pool: &'a SqlitePool,
}

impl<'a> SettingsService<'a> {
    pub(super) fn new(pool: &'a SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) async fn read(&self) -> Result<Settings, AppError> {
        let stored_theme =
            sqlx::query_scalar::<_, String>("SELECT value_json FROM settings WHERE key = 'theme'")
                .fetch_optional(self.pool)
                .await
                .map_err(|_| AppError::new(ErrorCode::SettingsReadFailed, "get_settings"))?;

        match stored_theme {
            None => Ok(Settings::default()),
            Some(json) => serde_json::from_str(&json)
                .map(|theme| Settings { theme })
                .map_err(|_| AppError::new(ErrorCode::SettingsInvalid, "get_settings")),
        }
    }

    pub(crate) async fn save(&self, settings: Settings) -> Result<Settings, AppError> {
        fn write_error() -> AppError {
            AppError::new(ErrorCode::SettingsWriteFailed, "save_settings")
        }

        let json = serde_json::to_string(&settings.theme).map_err(|_| write_error())?;
        let mut transaction = self.pool.begin().await.map_err(|_| write_error())?;
        sqlx::query(
            "INSERT INTO settings (key, value_json) VALUES ('theme', ?)
             ON CONFLICT (key) DO UPDATE SET value_json = excluded.value_json,
                  updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        )
        .bind(json)
        .execute(&mut *transaction)
        .await
        .map_err(|_| write_error())?;
        transaction.commit().await.map_err(|_| write_error())?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests;
