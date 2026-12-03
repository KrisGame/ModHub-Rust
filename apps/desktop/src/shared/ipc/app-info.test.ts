import { invoke } from "@tauri-apps/api/core";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { getAppInfo } from "./app-info";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

describe("get_app_info", () => {
  beforeEach(() => vi.resetAllMocks());

  it("requests real application metadata without arguments", async () => {
    const info = {
      name: "ModHub",
      version: "0.1.0",
      platform: "windows",
      architecture: "x86_64",
    };
    vi.mocked(invoke).mockResolvedValue(info);
    await expect(getAppInfo()).resolves.toEqual({ ok: true, info });
    expect(invoke).toHaveBeenCalledExactlyOnceWith("get_app_info");
  });

  it("rejects responses with invalid field types", async () => {
    vi.mocked(invoke).mockResolvedValue({ name: "ModHub", version: 1 });
    await expect(getAppInfo()).resolves.toEqual({
      ok: false,
      code: "INVALID_APP_INFO",
    });
  });

  it("returns a safe error when transport rejects", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("internal error details"));
    await expect(getAppInfo()).resolves.toEqual({
      ok: false,
      code: "APP_INFO_UNAVAILABLE",
    });
  });
});
