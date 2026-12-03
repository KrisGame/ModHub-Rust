import { invoke } from "@tauri-apps/api/core";
import { createAppError, normalizeIpcError } from "./app-error";
import type { IpcResult } from "./app-error";

export interface AppInfo {
  name: string;
  version: string;
  platform: string;
  architecture: string;
}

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

export async function getAppInfo(): Promise<IpcResult<AppInfo>> {
  try {
    const response = await invoke<unknown>("get_app_info");
    if (isAppInfo(response)) {
      return { ok: true, data: response };
    }
    return { ok: false, error: createAppError("INVALID_APP_INFO") };
  } catch (error) {
    return { ok: false, error: normalizeIpcError(error) };
  }
}
