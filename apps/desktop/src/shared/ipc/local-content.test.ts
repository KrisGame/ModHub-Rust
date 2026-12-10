import { invoke } from "@tauri-apps/api/core";
import { expect, it, vi } from "vitest";
import {
  identifyLocalContent,
  importLocalContent,
  setContentActivity,
  watchProfileContent,
} from "./local-content";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const mockedInvoke = vi.mocked(invoke);
const receipt = {
  transaction_id: "tx",
  profile_id: "profile",
  target_revision: "next",
  state: "completed",
};

it("imports user-selected bytes with bounded, ASCII metadata and no host path", async () => {
  const bytes = new Uint8Array([0x50, 0x4b]).buffer;
  const file = new File([bytes], "мод.jar");
  vi.spyOn(file, "arrayBuffer").mockResolvedValue(bytes);
  mockedInvoke.mockResolvedValueOnce({
    transaction: receipt,
    content_kind: "mod",
    relative_path: "mods/мод.jar",
    title: "Мод",
    compatibility: "unknown",
  });
  expect((await importLocalContent("profile", "rev", file)).ok).toBe(true);
  const [command, body, options] = mockedInvoke.mock.lastCall ?? [];
  expect(command).toBe("import_local_content");
  expect(body).toBe(bytes);
  const metadata = new Headers(options?.headers).get("x-modhub-import") ?? "";
  expect(metadata).toMatch(/^[\x20-\x7e]+$/);
  expect(JSON.parse(metadata)).toEqual({
    profile_id: "profile",
    expected_revision: "rev",
    filename: "мод.jar",
    datapack_world: null,
  });
});

it("passes only the selected activity and freshness evidence to the native transaction", async () => {
  const activity = {
    profile_id: "profile",
    entry_key: "managed:mod",
    enabled: false,
  };
  mockedInvoke.mockResolvedValueOnce(receipt);
  const result = await setContentActivity(activity, {
    profile_revision: "before",
    snapshot_fingerprint: "digest",
    blocked_reason: null,
    coverage: "complete",
    affected_entries: [],
  });
  expect(result).toEqual({ ok: true, data: receipt });
  expect(mockedInvoke).toHaveBeenLastCalledWith("set_content_activity", {
    activity,
    expected_revision: "before",
    snapshot_fingerprint: "digest",
  });
});

it("rejects remote file IDs for probable matches and can stop a specific watch", async () => {
  mockedInvoke.mockResolvedValueOnce([
    {
      source: "curseforge",
      confidence: "probable_project",
      project: { source: "curseforge", id: 8 },
      file: { version: { source: "curseforge", id: 9 }, external_file: "9" },
    },
  ]);
  expect((await identifyLocalContent("profile", "manual:mod")).ok).toBe(false);
  mockedInvoke.mockResolvedValueOnce(null);
  expect(await watchProfileContent(null, "watch-id")).toEqual({
    ok: true,
    data: null,
  });
  expect(mockedInvoke).toHaveBeenLastCalledWith("watch_profile_content", {
    profile_id: null,
    watch_id: "watch-id",
  });
});
