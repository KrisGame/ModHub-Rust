import { beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import {
  archiveProfile,
  cloneProfile,
  createProfile,
  deleteProfile,
  getProfile,
  listProfiles,
  restoreProfile,
  updateProfile,
} from "./profiles";
import type { Profile } from "./profiles";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

const mockedInvoke = vi.mocked(invoke);

const sampleProfile: Profile = {
  id: "11111111-1111-4111-8111-111111111111",
  name: "Survival 1.21",
  description: "",
  icon: null,
  game_version: "1.21.1",
  loader: "fabric",
  loader_version: "0.16.4",
  java_selection: null,
  jvm_memory_mb: 4096,
  jvm_args: [],
  resolution: null,
  account_ref: null,
  state: "draft",
  revision: "22222222-2222-4222-8222-222222222222",
  directory_name: "profiles/11111111-1111-4111-8111-111111111111",
  created_at: "2026-12-10T00:00:00.000Z",
  updated_at: "2026-12-10T00:00:00.000Z",
  last_played_at: null,
  playtime_seconds: 0,
};

beforeEach(() => {
  mockedInvoke.mockReset();
});

it("invokes profile lifecycle IPC commands and validates responses", async () => {
  mockedInvoke.mockResolvedValueOnce([sampleProfile]);
  const listed = await listProfiles(true);
  expect(listed.ok).toBe(true);
  expect(mockedInvoke).toHaveBeenCalledWith("list_profiles", {
    include_archived: true,
  });

  mockedInvoke.mockResolvedValueOnce(sampleProfile);
  const fetched = await getProfile(sampleProfile.id);
  expect(fetched.ok).toBe(true);

  mockedInvoke.mockResolvedValueOnce(sampleProfile);
  const created = await createProfile({
    name: "Survival 1.21",
    game_version: "1.21.1",
    loader: "fabric",
  });
  expect(created.ok).toBe(true);

  mockedInvoke.mockResolvedValueOnce(sampleProfile);
  const updated = await updateProfile({
    id: sampleProfile.id,
    expected_revision: sampleProfile.revision,
    name: "Renamed",
  });
  expect(updated.ok).toBe(true);

  mockedInvoke.mockResolvedValueOnce(sampleProfile);
  const cloned = await cloneProfile({
    source_id: sampleProfile.id,
    expected_revision: sampleProfile.revision,
    name: "Clone",
    copy_worlds: true,
  });
  expect(cloned.ok).toBe(true);

  mockedInvoke.mockResolvedValueOnce({ ...sampleProfile, state: "archived" });
  const archived = await archiveProfile({
    id: sampleProfile.id,
    expected_revision: sampleProfile.revision,
  });
  expect(archived.ok).toBe(true);

  mockedInvoke.mockResolvedValueOnce(sampleProfile);
  const restored = await restoreProfile({
    id: sampleProfile.id,
    expected_revision: sampleProfile.revision,
  });
  expect(restored.ok).toBe(true);

  mockedInvoke.mockResolvedValueOnce({
    id: sampleProfile.id,
    directory_name: sampleProfile.directory_name,
  });
  const deleted = await deleteProfile({
    id: sampleProfile.id,
    expected_revision: sampleProfile.revision,
    confirm: true,
  });
  expect(deleted.ok).toBe(true);
});

it("rejects malformed profile responses and normalizes native profile errors", async () => {
  mockedInvoke.mockResolvedValueOnce({ bad: true });
  const invalid = await getProfile(sampleProfile.id);
  expect(invalid.ok).toBe(false);
  if (!invalid.ok) {
    expect(invalid.error.code).toBe("INVALID_PROFILE_RESPONSE");
  }

  mockedInvoke.mockRejectedValueOnce({
    code: "PROFILE_LOCKED",
    message_key: "error.profile_locked",
    params: {},
    retryable: true,
    correlation_id: "ipc-42",
  });
  const locked = await updateProfile({
    id: sampleProfile.id,
    expected_revision: sampleProfile.revision,
    name: "Blocked",
  });
  expect(locked.ok).toBe(false);
  if (!locked.ok) {
    expect(locked.error.code).toBe("PROFILE_LOCKED");
    expect(locked.error.retryable).toBe(true);
    expect(locked.error.correlation_id).toBe("ipc-42");
  }
});
