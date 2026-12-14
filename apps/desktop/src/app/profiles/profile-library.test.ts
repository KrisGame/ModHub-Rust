import { beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import type { Profile } from "../../shared/ipc/profiles";
import type { ProfileCardRecoveryState } from "../../shared/ipc/install";
import {
  blockedReason,
  executeProfileAction,
  selectProfiles,
} from "./profile-library";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const ipc = vi.mocked(invoke);
const profile: Profile = {
  id: "11111111-1111-4111-8111-111111111111",
  revision: "22222222-2222-4222-8222-222222222222",
  name: "Сборка 10",
  description: "",
  loader: "fabric",
  loader_version: "0.16.4",
  game_version: "1.21.1",
  icon: null,
  java_selection: null,
  jvm_memory_mb: null,
  jvm_args: [],
  resolution: null,
  account_ref: null,
  directory_name: "test-profile",
  state: "draft",
  created_at: "2026-10-10T00:00:00.000Z",
  updated_at: "2026-12-10T00:00:00.000Z",
  last_played_at: null,
  playtime_seconds: 0,
};

beforeEach(() => ipc.mockReset());

it("filters by name and archive state and sorts without changing the source order", () => {
  const active = {
    ...profile,
    id: "profile-two",
    name: "Сборка 2",
    updated_at: profile.created_at,
  };
  const archived = {
    ...profile,
    id: "profile-one",
    name: "Сборка 1",
    state: "archived" as const,
  };
  const input = [profile, archived, active];
  expect(selectProfiles(input, " СБОРКА ", "active", "name", "ru")).toEqual([
    active,
    profile,
  ]);
  expect(selectProfiles(input, "", "active", "updated", "ru")).toEqual([
    profile,
    active,
  ]);
  expect(selectProfiles(input, "", "archived", "created", "ru")).toEqual([
    archived,
  ]);
  expect(selectProfiles(input, "missing", "all", "name", "ru")).toEqual([]);
  expect(input).toEqual([profile, archived, active]);
});

it("blocks mutation during execution and recovery and preserves archive and deletion rules", () => {
  const recovery: ProfileCardRecoveryState = {
    profileId: profile.id,
    status: "rolling_back",
    statusKey: "install.recovery.rolling_back",
    lockReasonKey: "install.lock.rolling_back",
    isLocked: true,
    requiresRepair: false,
    indeterminate: true,
    percent: null,
    diagnostics: [],
  };
  expect(blockedReason("delete", profile, recovery)).toBe(
    "install.lock.rolling_back",
  );
  expect(blockedReason("clone", { ...profile, state: "needs_repair" })).toBe(
    "install.lock.needs_repair",
  );
  expect(blockedReason("clone", { ...profile, state: "running" })).toBe(
    "install.lock.running",
  );
  expect(
    blockedReason("restore", { ...profile, state: "archived" }),
  ).toBeUndefined();
  expect(blockedReason("edit", { ...profile, state: "archived" })).toBe(
    "profiles.state.archived",
  );
  expect(
    blockedReason("delete", { ...profile, state: "deleting" }),
  ).toBeUndefined();
});

it("requires both explicit consents for repair deletion and forwards the displayed revision", async () => {
  const repairing = { ...profile, state: "needs_repair" as const };
  const fields = new FormData();
  expect(
    (await executeProfileAction("delete", repairing, fields, { name: "" })).ok,
  ).toBe(false);
  fields.set("confirm_delete", "on");
  expect(
    (await executeProfileAction("delete", repairing, fields, { name: "" })).ok,
  ).toBe(false);
  expect(ipc).not.toHaveBeenCalled();
  fields.set("confirm_recovery", "on");
  ipc.mockResolvedValueOnce({
    id: profile.id,
    directory_name: profile.directory_name,
  });
  expect(
    (await executeProfileAction("delete", repairing, fields, { name: "" })).ok,
  ).toBe(true);
  expect(ipc).toHaveBeenCalledWith("delete_profile", {
    request: {
      id: profile.id,
      expected_revision: profile.revision,
      confirm: true,
    },
    confirm_recovery_loss: true,
  });
});

it("refuses a stale clone and passes the copy choices once the source has been reselected", async () => {
  const updated = { ...profile, revision: "updated" };
  const fields = new FormData();
  fields.set("name", "Copy");
  fields.set("copy_config", "on");
  ipc.mockResolvedValueOnce(updated);
  await expect(
    executeProfileAction("clone", profile, fields, { name: "" }),
  ).resolves.toMatchObject({
    ok: false,
    error: { code: "PROFILE_REVISION_MISMATCH" },
  });
  expect(ipc).toHaveBeenCalledExactlyOnceWith("get_profile", {
    id: profile.id,
  });
  ipc
    .mockResolvedValueOnce(updated)
    .mockResolvedValueOnce({ ...updated, name: "Copy" });
  expect(
    (await executeProfileAction("clone", updated, fields, { name: "" })).ok,
  ).toBe(true);
  expect(ipc).toHaveBeenLastCalledWith("clone_profile", {
    request: {
      source_id: profile.id,
      expected_revision: updated.revision,
      name: "Copy",
      copy_worlds: false,
      copy_config: true,
      copy_screenshots: false,
    },
  });
});

it("submits metadata edits and archive transitions with the revision from the form", async () => {
  const fields = new FormData();
  const patch = {
    name: "Updated",
    jvm_memory_mb: null,
    resolution: { width: 1024, height: 768 },
  };
  ipc.mockResolvedValue(profile);
  await executeProfileAction("edit", profile, fields, patch);
  expect(ipc).toHaveBeenLastCalledWith("update_profile", {
    profile: { ...patch, id: profile.id, expected_revision: profile.revision },
  });
  await executeProfileAction("archive", profile, fields, patch);
  expect(ipc).toHaveBeenLastCalledWith("archive_profile", {
    request: { id: profile.id, expected_revision: profile.revision },
  });
  await executeProfileAction(
    "restore",
    { ...profile, state: "archived" },
    fields,
    patch,
  );
  expect(ipc).toHaveBeenLastCalledWith("restore_profile", {
    request: { id: profile.id, expected_revision: profile.revision },
  });
});
