import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { startCatalogSearch } from "./catalog";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
  Channel: class {},
}));

describe("catalog start IPC", () => {
  beforeEach(() => vi.resetAllMocks());

  it("cancels a late acknowledgement and skips a superseded queued search", async () => {
    let acknowledge!: () => void;
    vi.mocked(invoke)
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            acknowledge = () => resolve(undefined);
          }),
      )
      .mockResolvedValue(undefined);
    let current = "A";
    const start = (requestId: string) =>
      startCatalogSearch(
        { requestId, query: "fixture", sources: ["modrinth"] },
        vi.fn(),
        () => requestId === current,
      );
    const first = start("A");
    await Promise.resolve();
    current = "B";
    const queued = start("B");
    current = "C";
    const latest = start("C");
    acknowledge();
    await Promise.all([first, queued, latest]);
    expect(
      vi
        .mocked(invoke)
        .mock.calls.map(([command, args]) =>
          command === "start_catalog_search"
            ? [
                command,
                (args as { query: { requestId: string } }).query.requestId,
              ]
            : [command, (args as { requestId: string }).requestId],
        ),
    ).toEqual([
      ["start_catalog_search", "A"],
      ["cancel_catalog_search", "A"],
      ["start_catalog_search", "C"],
    ]);
  });
});
