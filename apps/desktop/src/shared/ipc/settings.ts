import { invoke } from "@tauri-apps/api/core";
import { createAppError, normalizeIpcError } from "./app-error";
import type { IpcResult } from "./app-error";

export type Theme = "system" | "light" | "dark";

export interface Settings {
  theme: Theme;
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
      isTheme(response.theme)
    ) {
      return { ok: true, data: { theme: response.theme } };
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
