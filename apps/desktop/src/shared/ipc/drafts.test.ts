import { beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import {
  deleteBuildDraft,
  getBuildDraft,
  getProfileSnapshot,
  saveBuildDraft,
} from "./drafts";
import type { PersistentDraft, SaveDraftInput } from "./drafts";
import type { ProfileInstalledSnapshotDto } from "./preview";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

const mockedInvoke = vi.mocked(invoke);

const profileId = "22222222-2222-4222-8222-222222222222";
const profileRev = "33333333-3333-4333-8333-333333333333";
const draftRev = "44444444-4444-4444-8444-444444444444";

const sampleDraftInput: SaveDraftInput = {
  profile_id: profileId,
  draft_revision: draftRev,
  game_version: "1.21.1",
  loader: "fabric",
  loader_version: "0.16.4",
  side: "client",
  datapack_world: null,
  selections: [
    {
      project: { source: "modrinth", id: "sodium" },
      version: { source: "modrinth", id: "v1" },
      file: null,
      kind: "mod",
      pin: "version",
    },
  ],
  policy: {
    channels: "release_only",
    allowed_sources: ["modrinth"],
    preferred_source: "modrinth",
    allow_source_alternatives: false,
    replace_compatible_installed: false,
  },
  relationship_choices: [],
  pins: [{ target_key: "entry-sodium", mode: "version" }],
  removals: [],
};

const sampleDraft: PersistentDraft = {
  schema_version: 1,
  profile_id: profileId,
  profile_revision: profileRev,
  draft_revision: draftRev,
  game_version: "1.21.1",
  loader: "fabric",
  loader_version: "0.16.4",
  java_version: null,
  side: "client",
  datapack_world: null,
  selections: sampleDraftInput.selections,
  policy: sampleDraftInput.policy,
  relationship_choices: [],
  pins: sampleDraftInput.pins,
  removals: [],
  updated_at: "2026-12-10T10:00:00Z",
};

const sampleSnapshot: ProfileInstalledSnapshotDto = {
  profile_id: profileId,
  profile_revision: profileRev,
  lockfile: {
    status: "valid",
    schema_version: 1,
    profile_revision: profileRev,
    entry_count: 1,
  },
  entries: [],
  counts: {
    managed: 1,
    manual: 0,
    untracked: 0,
    locally_modified: 0,
    missing: 0,
    disabled: 0,
  },
  warnings: [],
  complete: true,
  stale: false,
  truncated: false,
  state_fingerprint: "b".repeat(64),
};

beforeEach(() => {
  mockedInvoke.mockReset();
});

it("saves, loads, and deletes persistent build drafts with strict validation", async () => {
  mockedInvoke.mockResolvedValueOnce(sampleDraft);
  const saved = await saveBuildDraft(sampleDraftInput);
  expect(saved.ok).toBe(true);
  if (saved.ok) {
    expect(saved.data.profile_revision).toBe(profileRev);
  }
  expect(mockedInvoke).toHaveBeenCalledWith("save_build_draft", {
    draft: sampleDraftInput,
  });

  mockedInvoke.mockResolvedValueOnce({
    status: "loaded",
    draft: sampleDraft,
    profile_revision_changed: true,
    current_profile_revision: "55555555-5555-4555-8555-555555555555",
    recalculation_required: true,
  });
  const loaded = await getBuildDraft(profileId);
  expect(loaded.ok).toBe(true);
  if (loaded.ok && loaded.data.status === "loaded") {
    expect(loaded.data.profile_revision_changed).toBe(true);
    expect(loaded.data.recalculation_required).toBe(true);
  }

  mockedInvoke.mockResolvedValueOnce({
    status: "corrupted",
    reason: "invalid_json",
  });
  const corrupted = await getBuildDraft(profileId);
  expect(corrupted.ok).toBe(true);
  if (corrupted.ok) {
    expect(corrupted.data.status).toBe("corrupted");
  }

  mockedInvoke.mockResolvedValueOnce({ deleted: true });
  const deleted = await deleteBuildDraft(profileId);
  expect(deleted.ok).toBe(true);
  if (deleted.ok) {
    expect(deleted.data.deleted).toBe(true);
  }

  // L2: Empty string profileId must be forwarded for backend validation, never coerced to standalone
  mockedInvoke.mockRejectedValueOnce({
    code: "INVALID_REQUEST",
    message_key: "error.invalid_request",
    params: {},
    retryable: false,
    correlation_id: "ipc-1",
  });
  const emptyIdRes = await deleteBuildDraft("");
  expect(emptyIdRes.ok).toBe(false);
  expect(mockedInvoke).toHaveBeenCalledWith("delete_build_draft", {
    profile_id: "",
  });

  mockedInvoke.mockResolvedValueOnce({ unexpected: true });
  const invalid = await getBuildDraft(null);
  expect(invalid.ok).toBe(false);
  if (!invalid.ok) {
    expect(invalid.error.code).toBe("INVALID_DRAFT_RESPONSE");
  }
});

it("loads profile installed snapshot and rejects malformed shapes", async () => {
  mockedInvoke.mockResolvedValueOnce(sampleSnapshot);
  const snap = await getProfileSnapshot(profileId);
  expect(snap.ok).toBe(true);
  if (snap.ok) {
    expect(snap.data.complete).toBe(true);
    expect(snap.data.counts.managed).toBe(1);
  }
  expect(mockedInvoke).toHaveBeenCalledWith("get_profile_snapshot", {
    profile_id: profileId,
  });

  mockedInvoke.mockResolvedValueOnce({ bad: true });
  const bad = await getProfileSnapshot(profileId);
  expect(bad.ok).toBe(false);
  if (!bad.ok) {
    expect(bad.error.code).toBe("INVALID_PROFILE_RESPONSE");
  }
});
