import { describe, expect, it } from "vitest";
import {
  captureAnchor,
  catalogLayout,
  catalogViews,
  projectKey,
  restoreAnchor,
  visibleRange,
} from "./catalog-layout";

const keys = Array.from({ length: 720 }, (_, index) =>
  projectKey({
    id: { source: "modrinth", id: String(index) },
    title: "Same name",
    summary: null,
  }),
);

describe("catalog layout", () => {
  it("uses the source namespace and full ID for identity", () => {
    const card = { title: "Same name", summary: null } as const;
    expect(
      projectKey({ ...card, id: { source: "modrinth", id: "123" } }),
    ).not.toBe(projectKey({ ...card, id: { source: "curseforge", id: 123 } }));
    expect(new Set(keys).size).toBe(720);
  });

  it("restores the same row and relative offset across views and resize", () => {
    const narrow = catalogLayout("grid", 420);
    const wide = catalogLayout("grid", 900);
    const table = catalogLayout("table", 420);
    const top = 43 * narrow.stride + 23;
    const anchor = captureAnchor(keys, narrow, top)!;
    expect(anchor.key).toBe(keys[43]);
    expect(restoreAnchor(keys, wide, anchor, 250)).toBe(
      Math.floor(43 / wide.columns) * wide.stride + 23,
    );
    expect(restoreAnchor(keys, table, anchor, 200)).toBe(
      43 * table.stride + 23,
    );
    expect(restoreAnchor(keys, narrow, anchor, 250)).toBe(top);
    expect(restoreAnchor([...keys, "new page"], narrow, anchor, 250)).toBe(top);
  });

  it("falls back to the former index, clamped to the viewport", () => {
    const layout = catalogLayout("list", 420);
    const anchor = captureAnchor(keys, layout, 31 * layout.stride + 4)!;
    expect(
      restoreAnchor(
        keys.filter((_, index) => index !== 31),
        layout,
        anchor,
        250,
      ),
    ).toBe(31 * layout.stride + 4);
    expect(restoreAnchor(keys.slice(0, 3), layout, anchor, 200)).toBe(40);
    expect(restoreAnchor([], layout, anchor, 200)).toBe(0);
  });

  it.each(catalogViews)(
    "restores a removed duplicate to its surviving %s slot",
    (view) => {
      const layout = catalogLayout(view, 650);
      const top = 36 * layout.stride + 13;
      const anchor = captureAnchor(keys, layout, top)!;
      const survivor = keys[4 * layout.columns];
      const aliases = new Map([[anchor.key, survivor]]);
      const merged = keys.filter((key) => key !== anchor.key);
      expect(restoreAnchor(merged, layout, anchor, 250, aliases)).toBe(
        4 * layout.stride + 13,
      );
      expect(restoreAnchor(keys, layout, anchor, 250)).toBe(top);
    },
  );

  it.each([100, 240, 720, 1000])(
    "bounds mounted results for %i projects",
    (count) => {
      for (const view of catalogViews) {
        for (const width of [420, 1160]) {
          const layout = catalogLayout(view, width);
          const { rows } = visibleRange(count, layout, 0, 400);
          const { start, end } = visibleRange(
            count,
            layout,
            rows * layout.stride - 400,
            400,
          );
          expect(end).toBe(rows);
          expect((end - start) * layout.columns).toBeLessThan(40);
        }
      }
    },
  );
});
