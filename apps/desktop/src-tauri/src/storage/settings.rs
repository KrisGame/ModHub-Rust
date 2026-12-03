use serde::{Deserialize, Serialize};
use sqlx::{SqlitePool, SqliteTransaction};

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
    pub(crate) language: Language,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Language {
    #[default]
    System,
    Ru,
    En,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SettingsUpdate {
    pub(crate) theme: Theme,
    #[serde(default)]
    pub(crate) language: LanguageUpdate,
}

#[derive(Default)]
pub(crate) struct LanguageUpdate(Option<Language>);

impl<'de> Deserialize<'de> for LanguageUpdate {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        Language::deserialize(input).map(|language| Self(Some(language)))
    }
}

pub(crate) struct SettingsService<'a> {
    pool: &'a SqlitePool,
}

impl<'a> SettingsService<'a> {
    pub(super) fn new(pool: &'a SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) async fn read(&self) -> Result<Settings, AppError> {
        let rows = sqlx::query_as::<_, (String, String)>(
            "SELECT key, value_json FROM settings WHERE key IN ('theme', 'language')",
        )
        .fetch_all(self.pool)
        .await
        .map_err(|_| AppError::new(ErrorCode::SettingsReadFailed, "get_settings"))?;
        let mut settings = Settings::default();
        for (key, json) in rows {
            if key == "theme" {
                settings.theme = serde_json::from_str(&json)
                    .map_err(|_| AppError::new(ErrorCode::SettingsInvalid, "get_settings"))?;
            } else {
                settings.language = decode_language(&json);
            }
        }
        Ok(settings)
    }

    pub(crate) async fn save(&self, update: SettingsUpdate) -> Result<Settings, AppError> {
        let mut transaction = self.pool.begin().await.map_err(|_| write_error())?;
        write_setting(&mut transaction, "theme", update.theme).await?;
        let language = if let Some(language) = update.language.0 {
            write_setting(&mut transaction, "language", language).await?;
            language
        } else {
            sqlx::query_scalar::<_, String>(
                "SELECT value_json FROM settings WHERE key = 'language'",
            )
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|_| write_error())?
            .as_deref()
            .map_or_else(Language::default, decode_language)
        };
        transaction.commit().await.map_err(|_| write_error())?;
        Ok(Settings {
            theme: update.theme,
            language,
        })
    }
}

fn decode_language(json: &str) -> Language {
    serde_json::from_str(json).unwrap_or_default()
}

fn write_error() -> AppError {
    AppError::new(ErrorCode::SettingsWriteFailed, "save_settings")
}

async fn write_setting(
    transaction: &mut SqliteTransaction<'_>,
    key: &str,
    value: impl Serialize,
) -> Result<(), AppError> {
    let json = serde_json::to_string(&value).map_err(|_| write_error())?;
    sqlx::query(
        "INSERT INTO settings (key, value_json) VALUES (?, ?)
         ON CONFLICT (key) DO UPDATE SET value_json = excluded.value_json,
              updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
    )
    .bind(key)
    .bind(json)
    .execute(&mut **transaction)
    .await
    .map_err(|_| write_error())?;
    Ok(())
}

#[cfg(test)]
mod tests;
