import { invoke } from "@tauri-apps/api/core";
import { beforeEach, expect, it, vi } from "vitest";
import { getSettings, saveSettings } from "./settings";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
beforeEach(() => vi.resetAllMocks());

it("reads settings from Rust", async () => {
  vi.mocked(invoke).mockResolvedValue({ theme: "system" });
  await expect(getSettings()).resolves.toEqual({
    ok: true,
    data: { theme: "system" },
  });
  expect(invoke).toHaveBeenCalledExactlyOnceWith("get_settings", undefined);
});

it("uses the committed response and sends only the typed settings argument", async () => {
  vi.mocked(invoke).mockResolvedValue({
    theme: "light",
    detail: "opaque-test-value",
  });
  await expect(saveSettings({ theme: "light" })).resolves.toEqual({
    ok: true,
    data: { theme: "light" },
  });
  expect(invoke).toHaveBeenCalledExactlyOnceWith("save_settings", {
    settings: { theme: "light" },
  });
});

it.each([null, {}, { theme: "invalid" }, { theme: 10 }])(
  "rejects invalid settings responses",
  async (response) => {
    vi.mocked(invoke).mockResolvedValue(response);
    await expect(getSettings()).resolves.toMatchObject({
      ok: false,
      error: { code: "INVALID_SETTINGS_RESPONSE" },
    });
  },
);

it("returns a safe write failure", async () => {
  const error = {
    code: "SETTINGS_WRITE_FAILED",
    message_key: "error.settings_write_failed",
    retryable: false,
    params: {},
    correlation_id: "ipc-3",
  };
  vi.mocked(invoke).mockRejectedValue({ ...error, debug: "opaque-test-value" });
  await expect(saveSettings({ theme: "dark" })).resolves.toEqual({
    ok: false,
    error,
  });
});
