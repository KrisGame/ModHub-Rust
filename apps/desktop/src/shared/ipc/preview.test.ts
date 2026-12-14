import { beforeEach, expect, it, vi } from "vitest";
import { listenActivityEvent } from "./activity-events";
import { invoke } from "@tauri-apps/api/core";
import {
  cancelInstallationPreview,
  formatKnownBytes,
  previewInstallation,
  verifyPreviewFreshness,
} from "./preview";
import type { InstallPlanDto, PreviewRequest } from "./preview";

vi.mock("./activity-events", () => ({ listenActivityEvent: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

const mockedInvoke = vi.mocked(invoke);

const sampleRequest: PreviewRequest = {
  revision: "11111111-1111-4111-8111-111111111111",
  game_version: "1.21.1",
  loader: "fabric",
  side: "client",
  datapack_world: null,
  roots: [
    {
      project: { source: "modrinth", id: "sodium" },
      version: { source: "modrinth", id: "v1" },
      file: null,
      kind: "mod",
    },
  ],
  policy: {
    channels: "release_only",
    allowed_sources: null,
    preferred_source: null,
    allow_source_alternatives: false,
    replace_compatible_installed: false,
  },
  relationship_choices: [],
  profile_id: null,
  removals: [],
  confirmations: [],
};

const samplePlan: InstallPlanDto = {
  revision: sampleRequest.revision,
  status: "fully_resolved",
  environment: {
    game_version: "1.21.1",
    loader: "fabric",
    loader_version: null,
    java_version: null,
    side: "client",
  },
  datapack_world: null,
  datapack_world_required: false,
  selections: [],
  policy: sampleRequest.policy,
  download_estimate: { files: 1, known_bytes: "2048", unknown_sizes: 0 },
  freshness: {
    revision: sampleRequest.revision,
    profile_revision: "00000000-0000-0000-0000-000000000000",
    snapshot_fingerprint: "a".repeat(64),
  },
  reverse_coverage: "complete",
  compatibility_state: "compatible_metadata",
  compatibility_findings: [],
  actions: [],
  relationships: [],
  issues: [],
  alternatives: [],
  alternative_search: { checked: 0, incomplete: [] },
  orphan_suggestions: [],
  rejected_confirmations: [],
};

beforeEach(() => {
  mockedInvoke.mockReset();
});

it("invokes preview_installation and validates the response shape", async () => {
  mockedInvoke.mockResolvedValueOnce(samplePlan);
  const res = await previewInstallation(sampleRequest);
  expect(res.ok).toBe(true);
  if (res.ok) {
    expect(res.data.status).toBe("fully_resolved");
    expect(res.data.download_estimate.files).toBe(1);
  }
  expect(mockedInvoke).toHaveBeenCalledWith("preview_installation", {
    request: sampleRequest,
  });

  mockedInvoke.mockResolvedValueOnce({ unexpected: true });
  const invalid = await previewInstallation(sampleRequest);
  expect(invalid.ok).toBe(false);
  if (!invalid.ok) {
    expect(invalid.error.code).toBe("PROVIDER_INVALID_RESPONSE");
  }
});

it("invokes cancel_installation_preview and verify_preview_freshness", async () => {
  mockedInvoke.mockResolvedValueOnce(undefined);
  const cancelled = await cancelInstallationPreview(sampleRequest.revision);
  expect(cancelled.ok).toBe(true);
  expect(mockedInvoke).toHaveBeenCalledWith("cancel_installation_preview", {
    revision: sampleRequest.revision,
  });

  mockedInvoke.mockResolvedValueOnce({
    fresh: false,
    current: samplePlan.freshness,
    reasons: ["revision_mismatch"],
  });
  const check = await verifyPreviewFreshness({
    expected: samplePlan.freshness,
    request: sampleRequest,
  });
  expect(check.ok).toBe(true);
  if (check.ok) {
    expect(check.data.fresh).toBe(false);
    expect(check.data.reasons).toEqual(["revision_mismatch"]);
  }
});

it("formats known bytes safely including u128 strings", () => {
  expect(formatKnownBytes("512", "en")).toBe("512 B");
  expect(formatKnownBytes("2048", "en")).toBe("2 KiB");
  expect(formatKnownBytes("1048576", "en")).toBe("1 MiB");
  expect(formatKnownBytes("36893488147419103230", "en")).toContain("TiB");
});

it("only reports matching preflight stages and disconnects on completion", async () => {
  const report = vi.fn(),
    off = vi.fn();
  vi.mocked(listenActivityEvent).mockImplementationOnce(
    async (name, receive) => {
      expect(name).toBe("preview:preflight");
      receive({ revision: "other", stage: "downloading" });
      for (const stage of ["downloading", "invented", "analyzing", "resolving"])
        receive({ revision: sampleRequest.revision, stage });
      return off;
    },
  );
  mockedInvoke.mockResolvedValueOnce(samplePlan);
  await previewInstallation(sampleRequest, ["none"], {
    active: () => true,
    report,
  });
  expect(mockedInvoke).toHaveBeenCalledWith("preview_installation", {
    request: sampleRequest,
    pins: ["none"],
    preflight: true,
  });
  expect(report.mock.calls.flat()).toEqual([
    "downloading",
    "analyzing",
    "resolving",
  ]);
  expect(off).toHaveBeenCalledOnce();
});
it("does not start a cancelled preflight after subscribing", async () => {
  const off = vi.fn();
  vi.mocked(listenActivityEvent).mockResolvedValueOnce(off);
  const result = await previewInstallation(sampleRequest, ["none"], {
    active: () => false,
    report: vi.fn(),
  });
  expect(result).toMatchObject({
    ok: false,
    error: { code: "PROVIDER_CANCELLED" },
  });
  expect(mockedInvoke).not.toHaveBeenCalled();
  expect(off).toHaveBeenCalledOnce();
});
