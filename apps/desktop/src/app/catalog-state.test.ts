import { describe, expect, it } from "vitest";
import { parseUpdate } from "../shared/ipc/catalog";
import { projectKey } from "./catalog-layout";
import {
  applyUpdate,
  pageToRequest,
  pendingPage,
  pendingSearch,
} from "./catalog-state";

function ready(
  id: string,
  source: "modrinth" | "curseforge",
  page = 1,
  next = "more",
  matches?: unknown[],
) {
  return parseUpdate({
    request_id: id,
    source,
    status: "ready",
    page,
    next,
    matches,
    projects: [
      {
        id: { source, id: source === "modrinth" ? "1" : 1 },
        title: "Same project name",
        summary: null,
      },
    ],
  })!;
}

const membership = {
  canonical_id: "12345678-1234-4234-8234-123456789abc",
  projects: [
    { source: "modrinth", id: "1" },
    { source: "curseforge", id: 1 },
  ],
};

describe("catalog results", () => {
  it("uses provider-primary metadata and retains the first slot through merge and split", () => {
    const loading = pendingSearch("current", ["modrinth", "curseforge"]);
    const partial = applyUpdate(loading, ready("current", "curseforge"));
    const finished = applyUpdate(
      partial,
      ready("current", "modrinth", 1, "end", [membership]),
    );
    expect(finished.cards).toHaveLength(1);
    expect(finished.cards[0].id.source).toBe("modrinth");
    expect(finished.cards[0].canonicalId).toBe(membership.canonical_id);
    expect(
      finished.cards[0].listings?.map((listing) => listing.id.source),
    ).toEqual(["modrinth", "curseforge"]);
    expect(projectKey(finished.cards[0])).toBe(projectKey(partial.cards[0]));
    const expired = parseUpdate({ request_id: "current", matches: [] })!;
    const split = applyUpdate(finished, expired);
    expect(split.cards).toEqual(finished.listings);
    expect(split.cards[0]).toBe(partial.cards[0]);
    const replacement = pendingSearch("replacement", ["modrinth"]);
    expect(applyUpdate(replacement, expired)).toBe(replacement);
  });

  it("rejects overlapping or foreign memberships from IPC", () => {
    expect(
      ready("current", "modrinth", 1, "end", [
        membership,
        {
          ...membership,
          canonical_id: "22345678-1234-4234-8234-123456789abc",
        },
      ]),
    ).toBeUndefined();
    expect(
      ready("current", "modrinth", 1, "end", [
        {
          ...membership,
          projects: [membership.projects[0], { source: "local", id: "1" }],
        },
      ]),
    ).toBeUndefined();
  });
  it("appends partial results and keeps the first results in place", () => {
    const loading = pendingSearch("current", ["modrinth", "curseforge"]);
    const partial = applyUpdate(loading, ready("current", "curseforge"));
    expect(partial.statuses.modrinth?.status).toBe("loading");
    const finished = applyUpdate(partial, ready("current", "modrinth"));
    expect(finished.cards.map((card) => card.id.source)).toEqual([
      "curseforge",
      "modrinth",
    ]);
    expect(finished.cards[0]).toBe(partial.cards[0]);
    expect(applyUpdate(finished, ready("current", "modrinth"))).toBe(finished);
  });

  it("ignores late results and errors through successive replacements", () => {
    const current = pendingSearch("C", ["modrinth", "curseforge"]);
    expect(applyUpdate(current, ready("A", "modrinth"))).toBe(current);
    expect(
      applyUpdate(current, {
        request_id: "B",
        source: "modrinth",
        page: 1,
        outcome: {
          status: "error",
          error: {
            code: "PROVIDER_UNAVAILABLE",
            message_key: "error.provider_unavailable",
            params: {},
            retryable: true,
            correlation_id: null,
          },
        },
      }),
    ).toBe(current);
    const partial = applyUpdate(current, {
      request_id: "C",
      source: "curseforge",
      page: 1,
      outcome: { status: "unavailable" },
    });
    expect(partial.statuses.modrinth?.status).toBe("loading");
    const empty = applyUpdate(partial, {
      request_id: "C",
      source: "modrinth",
      page: 1,
      outcome: { status: "ready", projects: [], next: "end" },
    });
    expect(empty.statuses.modrinth).toEqual({
      status: "ready",
      projects: [],
      next: "end",
      page: 1,
    });
    expect(empty.cards).toEqual([]);
  });

  it("rejects foreign source IDs at the IPC boundary", () => {
    expect(
      parseUpdate({
        request_id: "C",
        source: "modrinth",
        page: 1,
        next: "end",
        status: "ready",
        projects: [
          {
            id: { source: "curseforge", id: 8 },
            title: "Fixture",
            summary: null,
          },
        ],
      }),
    ).toBeUndefined();
  });

  it("keeps other sources and cards while loading another page", () => {
    const first = applyUpdate(
      pendingSearch("A", ["modrinth", "curseforge"]),
      ready("A", "modrinth"),
    );
    const second = pendingPage(first, "modrinth", 2);
    expect(second.cards).toBe(first.cards);
    expect(second.statuses.curseforge).toBe(first.statuses.curseforge);
    expect(pendingPage(second, "modrinth", 2)).toBe(second);
    expect(applyUpdate(second, ready("A", "modrinth", 1))).toBe(second);
    expect(applyUpdate(second, ready("B", "modrinth", 2))).toBe(second);
    const ended = applyUpdate(second, ready("A", "modrinth", 2, "end"));
    expect(ended.cards[0]).toBe(first.cards[0]);
    expect(pageToRequest(ended.statuses.modrinth)).toBeUndefined();
  });
});
