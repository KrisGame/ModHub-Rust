import { describe, expect, it } from "vitest";
import { parseUpdate } from "../shared/ipc/catalog";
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
) {
  return parseUpdate({
    request_id: id,
    source,
    status: "ready",
    page,
    next,
    projects: [
      {
        id: { source, id: source === "modrinth" ? "1" : 1 },
        title: "Same project name",
        summary: null,
      },
    ],
  })!;
}

describe("catalog results", () => {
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
