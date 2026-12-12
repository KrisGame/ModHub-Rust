import { it, expect } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { Gallery } from "./ProjectPage";
import { targetFilters, metadataHint, draftInput } from "./CatalogTarget";
import { createInitialDraftState, retargetDraft } from "./draft-preview";
import { parseUpdate } from "../shared/ipc/catalog";
import { pendingSearch, applyUpdate } from "./catalog-state";
import { ProjectDescription } from "./ProjectDescription";

const profile = {
  id: "p",
  loader: "fabric",
  game_version: "1.21.1",
  loader_version: "0.16.4",
} as const;
const project = { source: "modrinth", id: "a" } as const;
const version = { source: "modrinth", id: "v" } as const;
const file = { version, external_file: "a.jar" };
const card = {
  id: project,
  title: "Example",
  summary: null,
  kind: "mod",
} as const;

it("keeps sort, category and side independent of the mod loader and restores free search", () => {
  const filters = {
    sort: "downloads",
    environment: "client",
    kind: "world",
  } as const;
  expect(targetFilters(filters, profile)).toEqual({
    ...filters,
    gameVersion: "1.21.1",
  });
  expect(targetFilters({ ...filters, kind: "mod" }, profile).loader).toBe(
    "fabric",
  );
  expect(
    targetFilters({}, { ...profile, loader: "vanilla" }).loader,
  ).toBeUndefined();
  expect(targetFilters(filters)).toBe(filters);
});

it("distinguishes partial listing facets from a resolver decision", () => {
  expect(metadataHint(card, profile)).toBe("discoveryUnknown");
  expect(
    metadataHint(
      { ...card, gameVersions: ["1.21.1"], loaders: ["forge"] },
      profile,
    ),
  ).toBe("discoveryDifferent");
  expect(
    metadataHint(
      { ...card, gameVersions: ["1.21.1"], loaders: ["fabric"] },
      profile,
    ),
  ).toBe("discoveryMatch");
});

it("retains explicit file selection while dropping profile-specific removals and world", () => {
  const draft = retargetDraft(
    createInitialDraftState({
      datapackWorld: "old",
      removals: [{ kind: "by_key", key: "old" }],
      selections: [
        {
          project,
          version,
          file,
          kind: "mod",
          title: "A",
          versionLabel: "v",
          filename: "a.jar",
        },
      ],
    }),
    profile,
  );
  expect(draftInput(draft)).toMatchObject({
    profile_id: "p",
    game_version: "1.21.1",
    loader_version: "0.16.4",
    datapack_world: null,
    removals: [],
    selections: [{ project, version, file }],
  });
  expect(draftInput(retargetDraft(draft)).profile_id).toBeNull();
});

it("keeps same-title projects separate without a confirmed membership and validates counters", () => {
  let state = pendingSearch("q", ["modrinth", "curseforge", "local"]);
  for (const [source, id, downloads] of [
    ["modrinth", "a", 0],
    ["curseforge", 42, -1],
  ] as const) {
    const page = parseUpdate({
      request_id: "q",
      source,
      page: 1,
      status: "ready",
      next: "end",
      projects: [
        { ...card, id: { source, id }, downloads, categories: ["Tech", false] },
      ],
    });
    state = applyUpdate(state, page!);
  }
  state = applyUpdate(state, {
    request_id: "q",
    source: "local",
    page: 1,
    outcome: { status: "unavailable" },
  });
  expect(state.cards.map((c) => c.downloads)).toEqual([0, undefined]);
  expect(state.cards[0].categories).toEqual(["Tech"]);
  expect(state.cards.every((c) => !c.listings)).toBe(true);
});

it("renders only the chosen gallery preview and keeps blocked Markdown images inert", () => {
  const url = "https://cdn.modrinth.com/fixture.png";
  const html = renderToStaticMarkup(
    <Gallery
      images={[{ url, caption: "Fixture" }]}
      selection={url}
      selectImage={() => {}}
    />,
  );
  expect(html).toContain("<figcaption>Fixture</figcaption>");
  expect(html).toContain('loading="lazy"');
  expect(
    renderToStaticMarkup(
      <ProjectDescription
        text={"[![badge](https://elsewhere.invalid)](https://example.org)"}
      />,
    ),
  ).not.toMatch(/<img|<button/);
});
