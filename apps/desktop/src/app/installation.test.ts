import { buildPreviewRequest, withCatalogSelection } from "./draft-preview";
import { it, expect, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { restoreScope } from "./useInstallation";
import { draftInput } from "./CatalogTarget";
import { applyInstallation } from "../shared/ipc/installation";
import type { PersistentDraft } from "../shared/ipc/drafts";
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => vi.fn()),
}));
const profile = {
  id: "p",
  loader: "vanilla",
  game_version: "1.21.1",
  loader_version: null,
} as const;
const version = { source: "modrinth", id: "v" } as const;
const stored: PersistentDraft = {
  ...draftInput(restoreScope(profile)),
  schema_version: 1,
  profile_id: "p",
  profile_revision: "r",
  loader_version: null,
  side: "client",
  java_version: null,
  datapack_world: "world",
  updated_at: "now",
  selections: [
    {
      project: { ...version, id: "pack" },
      version,
      file: { version, external_file: "pack.zip" },
      pin: "file",
    },
  ],
};
it("roundtrips exact Vanilla world, version, file and pin without sharing scopes", () => {
  const input = draftInput(restoreScope(profile, stored));
  expect(input).toMatchObject({
    loader: { other: "vanilla" },
    datapack_world: "world",
    selections: stored.selections,
  });
  expect(() => restoreScope({ ...profile, id: "other" }, stored)).toThrow();
  expect(restoreScope(profile, stored, true)).toMatchObject({
    datapackWorld: "",
    confirmations: [],
    relationshipChoices: [],
    removals: [],
  });
  expect(restoreScope(profile, stored, true).revision).not.toBe(
    stored.draft_revision,
  );
});
const args = {
  profile_id: "p",
  plan_id: "one",
  expected: {
    revision: "d",
    profile_revision: "r",
    snapshot_fingerprint: "fp",
  },
};
const tx = {
  profile_id: "p",
  transaction_id: "tx",
  source_revision: "r",
  progress: {},
  cancellable: false,
  state: "completed",
  phase: "completed",
  commit_stage: "finalized",
};
it.each(["failed", "cancelled", "needs_repair", "rolling_back"])(
  "never reports success for %s or partial commits",
  async (phase) => {
    vi.mocked(invoke)
      .mockResolvedValueOnce({ ...tx, phase })
      .mockResolvedValueOnce({ ...tx, commit_stage: "fs_applied" });
    expect((await applyInstallation(args, vi.fn())).ok).toBe(false);
    expect((await applyInstallation(args, vi.fn())).ok).toBe(false);
  },
);
it("filters late events, unrelated profiles and sends no file operations", async () => {
  const off = vi.fn();
  vi.mocked(listen).mockImplementationOnce(async (_, cb) => {
    for (const [sequence, profile_id] of [
      [1, "q"],
      [2, "p"],
      [1, "p"],
    ] as const)
      cb({
        event: "install:changed",
        id: 1,
        payload: { sequence, transaction: { ...tx, profile_id } },
      } as Parameters<typeof cb>[0]);
    return off;
  });
  vi.mocked(invoke).mockResolvedValueOnce(tx);
  const report = vi.fn();
  expect(
    (await applyInstallation({ ...args, ...{ path: "untrusted" } }, report)).ok,
  ).toBe(true);
  expect(invoke).toHaveBeenLastCalledWith("apply_installation", args);
  expect(report).toHaveBeenCalledTimes(2);
  expect(off).toHaveBeenCalled();
});

it("preserves backend cancellation when the terminal event is absent", async () => {
  vi.mocked(invoke).mockRejectedValueOnce({
    code: "PROVIDER_CANCELLED",
    message_key: "error.provider_cancelled",
    retryable: false,
    params: {},
    correlation_id: "ipc-1",
  });
  expect(await applyInstallation(args, vi.fn())).toMatchObject({
    ok: false,
    error: { code: "PROVIDER_CANCELLED" },
  });
});

it("adds an exact catalog selection and replaces its version without duplicating a root", () => {
  const initial = restoreScope(profile);
  const file = { version, external_file: "pack.zip" };
  const selection = {
    project: { ...version, id: "pack" },
    version,
    file,
    title: "Pack",
    versionLabel: "v",
    filename: "pack.zip",
    kind: "resource_pack" as const,
    pin: "version" as const,
  };
  const chosen = withCatalogSelection(initial, selection);
  const v2 = { ...version, id: "v2" };
  const updated = withCatalogSelection(chosen, {
    ...selection,
    version: v2,
    file: { ...file, version: v2 },
    pin: undefined,
  });
  expect(draftInput(updated).selections).toEqual([
    {
      project: selection.project,
      version: v2,
      file: { ...file, version: v2 },
      kind: "resource_pack",
      pin: "version",
    },
  ]);
  expect(initial.selections).toEqual([]);
});

it("persists optional inferred choices while letting Resolver assess the evidence", () => {
  const draft = restoreScope(profile, {
    ...stored,
    relationship_choices: [
      {
        inferred: true,
        kind: "optional",
        origin: { project: version, artifact: null },
        target: {
          project: { ...version, id: "dep" },
          artifact: null,
          filename: null,
          declared_mod_id: null,
        },
        context: {
          game_versions: null,
          loaders: null,
          version_constraint: null,
        },
      },
    ],
  });
  expect(draftInput(draft).relationship_choices[0]?.inferred).toBe(true);
  expect(buildPreviewRequest(draft).relationship_choices[0]).not.toHaveProperty(
    "inferred",
  );
});
