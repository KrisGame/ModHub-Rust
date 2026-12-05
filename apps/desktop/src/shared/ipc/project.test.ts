import { invoke } from "@tauri-apps/api/core";
import { beforeEach, expect, it, vi } from "vitest";
import { openProject, readProject } from "./project";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const mockInvoke = vi.mocked(invoke);
const modrinth = { source: "modrinth", id: "fixture" } as const;
const curseforge = { source: "curseforge", id: 5 } as const;

beforeEach(() => vi.resetAllMocks());

it("cleans up a late registration and skips a cancelled pending view", async () => {
  const first = new AbortController();
  const skipped = new AbortController();
  let acknowledge!: () => void;
  mockInvoke
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          acknowledge = () => resolve(undefined);
        }),
    )
    .mockResolvedValueOnce(undefined)
    .mockResolvedValueOnce(undefined)
    .mockResolvedValueOnce({ action: "overview" });

  const pending = openProject("first", modrinth, first.signal);
  await Promise.resolve();
  first.abort();
  const superseded = openProject("skip", modrinth, skipped.signal);
  skipped.abort();
  const current = openProject(
    "current",
    curseforge,
    new AbortController().signal,
  );
  acknowledge();
  expect((await pending).ok).toBe(false);
  expect((await superseded).ok).toBe(false);
  expect((await current).ok).toBe(true);
  expect(mockInvoke.mock.calls).toEqual([
    ["start_project_view", { view: "first", project: modrinth }],
    ["close_project_view", { view: "first" }],
    ["start_project_view", { view: "current", project: curseforge }],
    ["read_project_view", { request: { action: "overview", view: "current" } }],
  ]);
});

it("loads another source without waiting for the previous provider and ignores its late response", async () => {
  const first = new AbortController();
  let markStarted!: () => void;
  const started = new Promise<void>((resolve) => {
    markStarted = resolve;
  });
  let finishSlow!: (value: unknown) => void;
  const slow = new Promise<unknown>((resolve) => {
    finishSlow = resolve;
  });
  mockInvoke
    .mockResolvedValueOnce(undefined)
    .mockImplementationOnce(() => {
      markStarted();
      return slow;
    })
    .mockResolvedValueOnce(undefined)
    .mockResolvedValueOnce(undefined)
    .mockResolvedValueOnce({ action: "overview" });

  const pending = openProject("first", modrinth, first.signal);
  await started;
  first.abort();
  const current = await openProject(
    "current",
    curseforge,
    new AbortController().signal,
  );
  expect(current.ok).toBe(true);
  finishSlow({ action: "overview" });
  expect(await pending).toMatchObject({
    ok: false,
    error: { code: "PROVIDER_CANCELLED" },
  });
  expect(mockInvoke).toHaveBeenCalledWith("close_project_view", {
    view: "first",
  });
});

it("keeps a changelog error separate from successful file and relationship reads", async () => {
  const version = { source: "curseforge", id: 21 } as const;
  mockInvoke
    .mockResolvedValueOnce({ action: "files", files: [] })
    .mockRejectedValueOnce({
      code: "PROVIDER_UNAVAILABLE",
      message_key: "error.provider_unavailable",
      retryable: true,
      correlation_id: "ipc-42",
    })
    .mockResolvedValueOnce({ action: "dependencies", entries: [] })
    .mockResolvedValueOnce({ action: "changelog", text: "<p>Fix</p>" });

  expect(await readProject("files", "view", { version })).toMatchObject({
    ok: true,
  });
  expect(await readProject("changelog", "view", { version })).toMatchObject({
    ok: false,
  });
  expect(await readProject("dependencies", "view", { version })).toMatchObject({
    ok: true,
  });
  expect(await readProject("changelog", "view", { version })).toMatchObject({
    ok: true,
  });
  expect(mockInvoke.mock.calls.map(([, input]) => input)).toEqual(
    ["files", "changelog", "dependencies", "changelog"].map((action) => ({
      request: { action, view: "view", version },
    })),
  );
});
