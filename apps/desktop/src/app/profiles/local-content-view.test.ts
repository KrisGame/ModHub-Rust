import { describe, expect, it } from "vitest";
import type { ProfileInstalledEntryDto } from "../../shared/ipc/preview";
import { captureAnchor, restoreAnchor, visibleRange } from "../catalog-layout";
import {
  defaultLocalView,
  selectLocalFiles,
  selectLocalWorlds,
} from "./local-content-view";
import { acceptsChange } from "./useLocalContent";

function file(
  overrides: Partial<ProfileInstalledEntryDto>,
): ProfileInstalledEntryDto {
  return {
    key: "key",
    content_kind: "mod",
    relative_path: "mods/a.jar",
    filename: "a.jar",
    metadata_title: "A",
    status: "untracked",
    enabled: true,
    present_on_disk: true,
    in_lockfile: false,
    origin: "unknown",
    pin: "none",
    explicit: false,
    locally_modified: false,
    metadata_reliability: "local_descriptor_only",
    project: null,
    version: null,
    file: null,
    version_number: null,
    declared_mod_ids: [],
    size_bytes: 10,
    actual_sha256: null,
    expected_sha256: null,
    provenance: {
      api_version: null,
      fetched_at_unix_ms: null,
      official_url: null,
    },
    ...overrides,
  };
}

describe("local content view", () => {
  const files = [
    file({
      key: "missing",
      filename: "test.jar",
      status: "missing",
      present_on_disk: false,
      origin: "managed",
    }),
    file({
      key: "active",
      metadata_title: "Demo 10",
      declared_mod_ids: ["тест"],
      size_bytes: 20,
    }),
    file({
      key: "off",
      metadata_title: "Demo 2",
      status: "disabled",
      enabled: false,
      origin: "manual",
    }),
    file({
      key: "pack",
      content_kind: "data_pack",
      relative_path: "saves/Build/datapacks/data.zip",
    }),
    file({
      key: "another-pack",
      content_kind: "data_pack",
      relative_path: "saves/Build 2/datapacks/data.zip",
    }),
  ];
  const keys = (overrides: Partial<typeof defaultLocalView>) =>
    selectLocalFiles(files, { ...defaultLocalView, ...overrides }, "ru").map(
      (item) => item.key,
    );

  it("searches filenames, titles, versions and declared IDs with locale matching", () => {
    expect(keys({ query: " ТЕС " })).toEqual(["active"]);
    expect(keys({ query: "TEST.JAR" })).toEqual(["missing"]);
    expect(keys({ query: "demo" })).toEqual(["off", "active"]);
  });

  it("combines activity, provenance and file state without treating missing files as disabled", () => {
    expect(
      keys({ activity: "disabled", origin: "manual", status: "disabled" }),
    ).toEqual(["off"]);
    expect(keys({ activity: "enabled", status: "missing" })).toEqual([]);
    expect(keys({ origin: "managed", status: "missing" })).toEqual(["missing"]);
    expect(keys({ sort: "size", activity: "enabled" })).toEqual(["active"]);
  });

  it("switches categories and scopes data packs to the exact world", () => {
    expect(keys({ category: "data_pack", world: "Build" })).toEqual(["pack"]);
    expect(keys({ category: "data_pack", world: "Build 2" })).toEqual([
      "another-pack",
    ]);
    expect(keys({ category: "shader_pack" })).toEqual([]);
    expect(keys({ category: "data_pack" })).toEqual([]);
  });

  it("filters worlds while retaining the backend world status", () => {
    const worlds = [
      { name: "Build 2", status: "unknown" },
      { name: "Build 1", status: "unavailable" },
      { name: "Sandbox", status: "valid" },
    ] as const;
    expect(
      selectLocalWorlds(worlds, { ...defaultLocalView, query: "build" }, "en"),
    ).toEqual([worlds[1], worlds[0]]);
  });

  it("keeps a stable row anchor through an insertion, with a bounded render range", () => {
    const layout = { columns: 1, stride: 56 };
    const keys = Array.from({ length: 1_000 }, (_, index) => String(index));
    const top = 56 * 499 + 8;
    const anchor = captureAnchor(keys, layout, top);
    expect(anchor).toEqual({ key: "499", index: 499, offset: 8 });
    expect(restoreAnchor(["new", ...keys], layout, anchor!, 400)).toBe(
      top + 56,
    );
    const range = visibleRange(keys.length, layout, top, 400);
    expect(range.end - range.start).toBeLessThanOrEqual(13);
  });

  it("rejects older, duplicate and foreign watcher events and accepts generation gaps", () => {
    const event = {
      profile_id: "one",
      watch_id: "watch",
      generation: 3,
      reconciliation_required: false,
      unavailable: false,
    };
    expect(
      acceptsChange(event, {
        ...event,
        generation: 6,
        reconciliation_required: true,
      }),
    ).toBe(true);
    expect(acceptsChange(event, { ...event, generation: 2 })).toBe(false);
    expect(acceptsChange(event, event)).toBe(false);
    expect(
      acceptsChange(event, { ...event, profile_id: "other", generation: 6 }),
    ).toBe(false);
    expect(
      acceptsChange(event, { ...event, watch_id: "stale", generation: 6 }),
    ).toBe(false);
  });
});
