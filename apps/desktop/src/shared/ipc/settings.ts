import { invoke } from "@tauri-apps/api/core";
import { createAppError, normalizeIpcError } from "./app-error";
import type { IpcResult } from "./app-error";

export type Theme = "system" | "light" | "dark";
export type Language = "system" | "ru" | "en";

export interface Settings {
  theme: Theme;
  language: Language;
}

export function isLanguage(value: unknown): value is Language {
  return value === "system" || value === "ru" || value === "en";
}

export function isTheme(value: unknown): value is Theme {
  return value === "system" || value === "light" || value === "dark";
}

async function requestSettings(
  command: "get_settings" | "save_settings",
  args?: { settings: Settings },
): Promise<IpcResult<Settings>> {
  try {
    const response = await invoke<unknown>(command, args);
    if (
      typeof response === "object" &&
      response !== null &&
      "theme" in response &&
      isTheme(response.theme) &&
      "language" in response &&
      isLanguage(response.language)
    ) {
      return {
        ok: true,
        data: { theme: response.theme, language: response.language },
      };
    }
    return { ok: false, error: createAppError("INVALID_SETTINGS_RESPONSE") };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}

export function getSettings(): Promise<IpcResult<Settings>> {
  return requestSettings("get_settings");
}

export function saveSettings(settings: Settings): Promise<IpcResult<Settings>> {
  return requestSettings("save_settings", { settings });
}
