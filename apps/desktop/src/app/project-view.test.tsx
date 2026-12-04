import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import type { ProjectVersion } from "../shared/ipc/project";
import { ProjectDescription } from "./ProjectDescription";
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
