import { describe, expect, it } from "vitest";
import { parseUpdate } from "../shared/ipc/catalog";
import { applyUpdate, pendingSearch } from "./catalog-state";

function ready(id: string, source: "modrinth" | "curseforge") {
  return parseUpdate({
    request_id: id,
    source,
    status: "ready",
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
      outcome: { status: "unavailable" },
    });
    expect(partial.statuses.modrinth?.status).toBe("loading");
    const empty = applyUpdate(partial, {
      request_id: "C",
      source: "modrinth",
      outcome: { status: "ready", projects: [] },
    });
    expect(empty.statuses.modrinth).toEqual({ status: "ready", projects: [] });
    expect(empty.cards).toEqual([]);
  });

  it("rejects foreign source IDs at the IPC boundary", () => {
    expect(
      parseUpdate({
        request_id: "C",
        source: "modrinth",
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
});
