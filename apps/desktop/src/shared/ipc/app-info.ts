import { invoke } from "@tauri-apps/api/core";

export interface AppInfo {
  name: string;
  version: string;
  platform: string;
  architecture: string;
}

export type AppInfoResult =
  | { ok: true; info: AppInfo }
  | { ok: false; code: "APP_INFO_UNAVAILABLE" | "INVALID_APP_INFO" };

function isAppInfo(value: unknown): value is AppInfo {
  return (
    typeof value === "object" &&
    value !== null &&
    "name" in value &&
    typeof value.name === "string" &&
    "version" in value &&
    typeof value.version === "string" &&
    "platform" in value &&
    typeof value.platform === "string" &&
    "architecture" in value &&
    typeof value.architecture === "string"
  );
}

export async function getAppInfo(): Promise<AppInfoResult> {
  try {
    const response = await invoke<unknown>("get_app_info");
    if (isAppInfo(response)) {
      return { ok: true, info: response };
    }
    return { ok: false, code: "INVALID_APP_INFO" };
  } catch {
    return { ok: false, code: "APP_INFO_UNAVAILABLE" };
  }
}
