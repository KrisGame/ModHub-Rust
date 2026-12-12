import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import { LocaleProvider } from "../shared/i18n/LocaleProvider";
import type {
  AlternativeDto,
  InstallPlanDto,
  ReconciledActionDto,
} from "../shared/ipc/preview";
import {
  applyAlternativeToDraft,
  buildPreviewRequest,
  createInitialDraftState,
} from "./draft-preview";
import type { DraftPreviewModel } from "./draft-preview";
import { InstallationPreviewPanel } from "./InstallationPreviewPanel";

function makeAction(
  overrides: Partial<ReconciledActionDto>,
): ReconciledActionDto {
  return {
    kind: "install",
    proposed_kind: null,
    version_order: null,
    replace_reason: null,
    remove_reason: null,
    conflict_reasons: [],
    target_location: {
      bucket: "mods",
      path_label: "mods/",
      requires_world: false,
    },
    installed: null,
    target: {
      project: { source: "modrinth", id: "mod-a" },
      version: { source: "modrinth", id: "v1" },
      file: {
        version: { source: "modrinth", id: "v1" },
        external_file: "mod-a-1.0.jar",
      },
    },
    target_filename: "mod-a-1.0.jar",
    target_size_bytes: 2048,
    target_version_number: "1.0.0",
    target_provenance: {
      api_version: "v2",
      fetched_at_unix_ms: 1700000000000,
      official_url: "https://modrinth.com/mod/mod-a",
    },
    selected_by_user: true,
    causes: ["user_selection"],
    confirmation: null,
    confirmed: false,
    reverse_impact: null,
    manual_download: null,
    ...overrides,
  };
}

function makePlan(overrides: Partial<InstallPlanDto>): InstallPlanDto {
  return {
    revision: "11111111-1111-4111-8111-111111111111",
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
    policy: {
      channels: "release_only",
      allowed_sources: null,
      preferred_source: null,
      allow_source_alternatives: false,
      replace_compatible_installed: false,
    },
    download_estimate: { files: 1, known_bytes: "2048", unknown_sizes: 0 },
    freshness: {
      revision: "11111111-1111-4111-8111-111111111111",
      profile_revision: "00000000-0000-0000-0000-000000000000",
      snapshot_fingerprint: "a".repeat(64),
    },
    reverse_coverage: "complete",
    compatibility_state: "compatible_metadata",
    compatibility_findings: [],
    actions: [makeAction({})],
    relationships: [],
    issues: [],
    alternatives: [],
    alternative_search: { checked: 0, incomplete: [] },
    orphan_suggestions: [],
    rejected_confirmations: [],
    ...overrides,
  };
}

function makeModel(
  plan: InstallPlanDto | null,
  overrides?: Partial<DraftPreviewModel>,
): DraftPreviewModel {
  const draft = createInitialDraftState({
    revision: plan?.revision ?? "11111111-1111-4111-8111-111111111111",
    selections: [
      {
        project: { source: "modrinth", id: "mod-a" },
        version: { source: "modrinth", id: "v1" },
        file: null,
        kind: "mod",
        title: "Mod A",
        versionLabel: "1.0.0",
        filename: "mod-a-1.0.jar",
      },
    ],
  });
  return {
    draft,
    plan,
    isPlanStale: plan !== null && plan.revision !== draft.revision,
    status: plan ? "ready" : "idle",
    recalculating: false,
    error: null,
    addSelection: vi.fn(),
    removeSelection: vi.fn(),
    clearDraft: vi.fn(),
    targetProfile: vi.fn(),
    setGameVersion: vi.fn(),
    setLoader: vi.fn(),
    setSide: vi.fn(),
    setDatapackWorld: vi.fn(),
    setChannelPolicy: vi.fn(),
    setAllowedSources: vi.fn(),
    setPreferredSource: vi.fn(),
    setAllowSourceAlternatives: vi.fn(),
    setReplaceCompatibleInstalled: vi.fn(),
    toggleRelationshipChoice: vi.fn(),
    applyAlternative: vi.fn(),
    confirmAction: vi.fn(),
    requestRemoval: vi.fn(),
    cancelRemoval: vi.fn(),
    cancelPreview: vi.fn(),
    retry: vi.fn(),
    ...overrides,
  };
}

it("renders all three plan statuses, disabled E07 install action, and honest partial notes", () => {
  for (const status of [
    "fully_resolved",
    "partially_resolved",
    "blocked",
  ] as const) {
    const html = renderToStaticMarkup(
      <LocaleProvider locale="en">
        <InstallationPreviewPanel
          model={makeModel(makePlan({ status }))}
          defaultExpanded
        />
      </LocaleProvider>,
    );
    expect(html).toContain(`data-plan-status="${status}"`);
    expect(html).toMatch(
      /<button[^>]*disabled=""[^>]*>Installation unavailable/,
    );
    expect(html).toContain("disabled");
    if (status === "partially_resolved") {
      expect(html).toContain("not confirmed compatibility");
    }
  }
});

it("renders pinned/manual files, manual download route, inferred status, datapack world warning, and alternatives", () => {
  const plan = makePlan({
    status: "partially_resolved",
    datapack_world_required: true,
    download_estimate: { files: 1, known_bytes: "2048", unknown_sizes: 1 },
    actions: [
      makeAction({
        kind: "requires_confirmation",
        causes: ["confirmation_required", "version_upgrade"],
        installed: {
          key: "pinned-1",
          selection: null,
          version_number: "1.0.0",
          filename: "pinned-mod.jar",
          in_lockfile: false,
          origin: "manual",
          pin: "version",
          locally_modified: true,
          provenance: {
            api_version: null,
            fetched_at_unix_ms: null,
            official_url: null,
          },
        },
        confirmation: {
          token: {
            revision: "11111111-1111-4111-8111-111111111111",
            profile_revision: "00000000-0000-0000-0000-000000000000",
            snapshot_fingerprint: "a".repeat(64),
            action_fingerprint: "b".repeat(64),
          },
          reasons: ["pinned_version", "manual_file"],
        },
      }),
      makeAction({
        kind: "manual",
        target_location: {
          bucket: "datapacks",
          path_label: "saves/<world>/datapacks/",
          requires_world: true,
        },
        causes: ["manual_download_required"],
        manual_download: {
          file: {
            version: { source: "curseforge", id: 9001 },
            external_file: "restricted.zip",
          },
          official_url: "https://www.curseforge.com/minecraft/mc-mods/demo",
          reason: "distribution_restricted",
        },
      }),
    ],
    relationships: [
      {
        from_project: { source: "modrinth", id: "mod-a" },
        from_version: { source: "modrinth", id: "v1" },
        to_project: { source: "modrinth", id: "inferred-lib" },
        to_version: { source: "modrinth", id: "v2" },
        role: "inferred",
        selected_by_user: true,
        selectable: true,
        choice: {
          origin: {
            project: { source: "modrinth", id: "mod-a" },
            artifact: null,
          },
          target: {
            project: { source: "modrinth", id: "inferred-lib" },
            artifact: null,
            filename: null,
            declared_mod_id: null,
          },
          kind: "recommended",
          context: {
            game_versions: null,
            loaders: null,
            version_constraint: null,
          },
        },
        relationship: {
          origin: {
            project: { source: "modrinth", id: "mod-a" },
            artifact: null,
          },
          target: {
            project: { source: "modrinth", id: "inferred-lib" },
            artifact: null,
            filename: null,
            declared_mod_id: null,
          },
          label: "Inferred Lib",
          kind: "recommended",
          context: {
            game_versions: null,
            loaders: null,
            version_constraint: null,
          },
          existence: "inferred",
          kind_status: "inferred",
          reason: "description_link",
          evidence: [],
        },
      },
    ],
    alternatives: [
      {
        change: {
          kind: "replace_root",
          from: {
            project: { source: "modrinth", id: "mod-a" },
            version: { source: "modrinth", id: "v1" },
            file: null,
          },
          to: {
            project: { source: "modrinth", id: "mod-a" },
            version: { source: "modrinth", id: "v2" },
            file: null,
          },
        },
        resolves_count: 1,
        files: [],
        manual_downloads: [],
      },
    ],
    rejected_confirmations: [
      {
        token: {
          revision: "22222222-2222-4222-8222-222222222222",
          profile_revision: "00000000-0000-0000-0000-000000000000",
          snapshot_fingerprint: "a".repeat(64),
          action_fingerprint: "c".repeat(64),
        },
        reason: "stale_revision",
      },
    ],
  });

  const html = renderToStaticMarkup(
    <LocaleProvider locale="ru">
      <InstallationPreviewPanel model={makeModel(plan)} defaultExpanded />
    </LocaleProvider>,
  );

  expect(html).toContain("Закреплено");
  expect(html).toContain("Ручной файл");
  expect(html).toContain("Изменён локально");
  expect(html).toContain("Вне lockfile");
  expect(html).toContain("Подтвердить для этой ревизии");
  expect(html).toContain("Открыть официальную страницу");
  expect(html).toContain("saves/&lt;world&gt;/datapacks/");
  expect(html).toContain('data-inferred="true"');
  expect(html).toContain("сохраняет статус даже после выбора");
  expect(html).toContain("Применить альтернативу");
  expect(html).toContain("stale_revision");
});

it("applying an alternative rotates revision and clears stale confirmations", () => {
  const initial = createInitialDraftState({
    selections: [
      {
        project: { source: "modrinth", id: "mod-a" },
        version: { source: "modrinth", id: "v1" },
        file: null,
        kind: "mod",
        title: "Mod A",
        versionLabel: "1.0.0",
        filename: null,
      },
    ],
    confirmations: [
      {
        revision: "11111111-1111-4111-8111-111111111111",
        profile_revision: "00000000-0000-0000-0000-000000000000",
        snapshot_fingerprint: "a".repeat(64),
        action_fingerprint: "b".repeat(64),
      },
    ],
  });
  const alt: AlternativeDto = {
    change: {
      kind: "replace_root",
      from: {
        project: { source: "modrinth", id: "mod-a" },
        version: { source: "modrinth", id: "v1" },
        file: null,
      },
      to: {
        project: { source: "modrinth", id: "mod-a" },
        version: { source: "modrinth", id: "v2" },
        file: null,
      },
    },
    resolves_count: 1,
    files: [],
    manual_downloads: [],
  };

  const next = applyAlternativeToDraft(initial, alt);
  expect(next.revision).not.toBe(initial.revision);
  expect(next.confirmations).toEqual([]);
  expect(next.selections[0].version.id).toBe("v2");

  const req = buildPreviewRequest(next);
  expect(req.revision).toBe(next.revision);
  expect(req.confirmations).toEqual([]);
});

it("marks an outdated plan as stale after cancellation and disables confirmation", () => {
  const plan = makePlan({
    revision: "11111111-1111-4111-8111-111111111111",
    actions: [
      makeAction({
        kind: "requires_confirmation",
        confirmation: {
          token: {
            revision: "11111111-1111-4111-8111-111111111111",
            profile_revision: "00000000-0000-0000-0000-000000000000",
            snapshot_fingerprint: "a".repeat(64),
            action_fingerprint: "b".repeat(64),
          },
          reasons: ["pinned_version"],
        },
      }),
    ],
  });
  const html = renderToStaticMarkup(
    <LocaleProvider locale="en">
      <InstallationPreviewPanel
        model={makeModel(plan, {
          isPlanStale: true,
          status: "cancelled",
          recalculating: false,
        })}
        defaultExpanded
      />
    </LocaleProvider>,
  );
  expect(html).toContain("Shown plan is outdated");
  expect(html).toContain("Retry");
  expect(html).toMatch(
    /<button[^>]*disabled=""[^>]*>Confirm for this revision/,
  );
});
