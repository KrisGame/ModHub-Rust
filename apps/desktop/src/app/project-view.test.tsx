import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { LocaleProvider } from "../shared/i18n/LocaleProvider";
import type {
  AssessedRelationship,
  ProjectVersion,
} from "../shared/ipc/project";
import { ProjectDescription } from "./ProjectDescription";
import {
  RelationshipList,
  ReverseRelationshipList,
} from "./ProjectRelationships";
import { visibleVersions } from "./project-view";

it("renders Markdown text and trusted link controls without active HTML or inline images", () => {
  const html = renderToStaticMarkup(
    <ProjectDescription
      text={[
        "## A **description**",
        "<script>fixture()</script>",
        "![external](https://elsewhere.invalid/image.png)",
        "[Local file](file:///fixture) [Website](https://example.org/)",
        '<iframe src="https://elsewhere.invalid"></iframe>',
      ].join("\n\n")}
    />,
  );
  expect(html).toContain("<strong>description</strong>");
  expect(html).toContain("Local file");
  expect(html).toContain('class="project-link">Website');
  expect(html).not.toMatch(
    /<(script|iframe|img|a)\b|file:\/\/|elsewhere\.invalid/,
  );
});

it("filters each actual version by game version, loader and channel together", () => {
  const base: ProjectVersion = {
    id: { source: "modrinth", id: "Example" },
    name: null,
    number: null,
    game_versions: ["1.21"],
    loaders: ["fabric"],
    channel: "release",
    published_at_unix_ms: null,
  };
  const entries = [
    { ...base, game_versions: ["1.20"] },
    { ...base, loaders: ["forge"] },
    { ...base, channel: "beta" as const },
    { ...base, loaders: null },
    base,
  ];
  expect(
    visibleVersions(entries, {
      game: " 1.21 ",
      loader: "fabric",
      channel: "release",
    }),
  ).toEqual([base]);
});

it("renders an inferred target safely and distinguishes partial reverse coverage", () => {
  const project = { source: "modrinth", id: "JER" } as const;
  const artifact = {
    scope: "version",
    id: { source: "modrinth", id: "jer-v1" },
  } as const;
  const row: AssessedRelationship = {
    origin: { project, artifact },
    target: {
      project: null,
      artifact: null,
      filename: null,
      declared_mod_id: null,
    },
    label: "<Fixture>",
    kind: "required",
    existence: "inferred",
    kind_status: "contradictory",
    reason: "conflicting_description",
    context: { game_versions: null, loaders: null, version_constraint: null },
    evidence: [],
  };
  const html = renderToStaticMarkup(
    <LocaleProvider locale="en">
      <RelationshipList entries={[row]} />
      <ReverseRelationshipList
        data={{
          coverage: "partial",
          official_url:
            "https://www.curseforge.com/minecraft/mc-mods/jei/relations/dependents",
          entries: [{ origin_kind: "mod", observation: row }],
        }}
      />
      <ReverseRelationshipList
        data={{ coverage: "partial", official_url: null, entries: [] }}
      />
      <ReverseRelationshipList />
    </LocaleProvider>,
  );
  expect(html).toContain("&lt;Fixture&gt;");
  expect(html).toContain("Target unresolved");
  expect(html).toContain("Relationship — Inferred");
  expect(html).toContain("Type — Contradictory");
  expect(html).toContain("[&quot;modrinth&quot;,&quot;jer-v1&quot;]");
  expect(html).toContain("Only relationships observed in this search");
  expect(html).toContain("Coverage is partial");
  expect(html).toContain("unavailable through this source integration");
  expect(html).toContain('class="project-link">Official page');
});
