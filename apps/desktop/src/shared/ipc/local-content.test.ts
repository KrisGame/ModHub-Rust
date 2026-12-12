import { invoke } from "@tauri-apps/api/core";
import { expect, it, vi } from "vitest";
import {
  identifyLocalContent,
  importLocalContent,
  previewContentActivity,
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

it("keeps a dependency block and the linked installed entries from native preview", async () => {
  const preview = {
    profile_revision: "before",
    snapshot_fingerprint: "generation",
    blocked_reason: "required_dependents",
    coverage: "partial",
    affected_entries: ["managed:consumer"],
  };
  mockedInvoke.mockResolvedValueOnce(preview);
  expect(
    await previewContentActivity({
      profile_id: "profile",
      entry_key: "managed:library",
      enabled: false,
    }),
  ).toEqual({ ok: true, data: preview });
});

it("returns exact, probable, no-match and unavailable source results independently", async () => {
  const exact = {
    source: "modrinth",
    confidence: "exact_file",
    project: { source: "modrinth", id: "project" },
    file: {
      version: { source: "modrinth", id: "v" },
      external_file: "archive.jar",
    },
  };
  const probable = {
    source: "curseforge",
    confidence: "probable_project",
    project: { source: "curseforge", id: 8 },
    file: null,
  };
  const unavailable = {
    source: "curseforge",
    confidence: "unavailable",
    project: null,
    file: null,
  };
  const noMatch = {
    source: "modrinth",
    confidence: "unknown",
    project: null,
    file: null,
  };
  for (const data of [
    [exact, unavailable],
    [noMatch, probable],
  ]) {
    mockedInvoke.mockResolvedValueOnce(data);
    expect(await identifyLocalContent("profile", "local:archive")).toEqual({
      ok: true,
      data,
    });
  }
});

it("passes the user's world selection and preserves a native revision conflict", async () => {
  const error = {
    code: "PROFILE_REVISION_MISMATCH",
    message_key: "error.profile_revision_mismatch",
    params: {},
    retryable: false,
    correlation_id: "ipc-42",
  };
  mockedInvoke.mockRejectedValueOnce(error);
  const file = new File(["archive"], "data.zip");
  expect(await importLocalContent("profile", "rev", file, "Build")).toEqual({
    ok: false,
    error,
  });
  const [, , options] = mockedInvoke.mock.lastCall ?? [];
  expect(
    JSON.parse(new Headers(options?.headers).get("x-modhub-import") ?? ""),
  ).toMatchObject({
    datapack_world: "Build",
    expected_revision: "rev",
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
