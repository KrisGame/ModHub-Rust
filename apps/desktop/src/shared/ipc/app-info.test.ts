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
    await expect(getAppInfo()).resolves.toEqual({ ok: true, data: info });
    expect(invoke).toHaveBeenCalledExactlyOnceWith("get_app_info");
  });

  it("rejects responses with invalid field types", async () => {
    vi.mocked(invoke).mockResolvedValue({ name: "ModHub", version: 1 });
    await expect(getAppInfo()).resolves.toEqual({
      ok: false,
      error: {
        code: "INVALID_APP_INFO",
        message_key: "error.invalid_app_info",
        params: {},
        retryable: false,
        correlation_id: null,
      },
    });
  });

  it("returns a safe error when transport rejects", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("internal error details"));
    await expect(getAppInfo()).resolves.toEqual({
      ok: false,
      error: {
        code: "IPC_UNAVAILABLE",
        message_key: "error.ipc_unavailable",
        params: {},
        retryable: true,
        correlation_id: null,
      },
    });
  });

  it("preserves the known native error envelope and strips unknown details", async () => {
    const error = {
      code: "INVALID_REQUEST",
      message_key: "error.invalid_request",
      params: {},
      retryable: false,
      correlation_id: "ipc-17",
    };
    vi.mocked(invoke).mockRejectedValue({
      ...error,
      debug: "opaque-test-value",
    });
    await expect(getAppInfo()).resolves.toEqual({ ok: false, error });
  });

  it.each([
    { code: "UNKNOWN_ERROR" },
    { message_key: "untrusted diagnostic" },
    { params: { detail: "opaque-test-value" } },
    { correlation_id: "opaque-test-value" },
    { retryable: true },
  ])("redacts malformed native envelopes", async (malformed) => {
    vi.mocked(invoke).mockRejectedValue({
      code: "INVALID_REQUEST",
      message_key: "error.invalid_request",
      params: {},
      retryable: false,
      correlation_id: "ipc-17",
      ...malformed,
    });
    await expect(getAppInfo()).resolves.toEqual({
      ok: false,
      error: {
        code: "IPC_UNAVAILABLE",
        message_key: "error.ipc_unavailable",
        params: {},
        retryable: true,
        correlation_id: null,
      },
    });
  });
});
