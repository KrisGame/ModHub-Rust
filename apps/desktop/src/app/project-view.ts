import { useCallback, useState } from "react";
import type { AppError } from "../shared/ipc/app-error";
import type { ProjectId } from "../shared/ipc/catalog";
import { createAppError } from "../shared/ipc/app-error";
import { openProject, readProject } from "../shared/ipc/project";
import type { ProjectVersion, VersionId } from "../shared/ipc/project";
import { useRequest } from "../shared/ui/useRequest";
import { sourceIdKey } from "../shared/ipc/catalog";

type VersionFilters = { game: string; loader: string; channel: string };

export function useProjectSource(
  project: ProjectId,
  activation: number | null,
) {
  const load = useCallback(
    async (signal: AbortSignal) => {
      if (activation === null) return null;
      const view = crypto.randomUUID();
      const result = await openProject(view, project, signal);
      return result.ok
        ? { ok: true as const, data: { ...result.data, view } }
        : result;
    },
    [project, activation],
  );
  return useRequest(load, { resetOnRequestChange: true });
}

export function useProjectSupplement(view: string) {
  const request = useCallback(
    () => readProject("supplement", view, {}),
    [view],
  );
  return useRequest(request);
}

export function useVersionSupplement(
  action: "changelog" | "dependencies",
  view: string,
  version: VersionId,
) {
  const request = useCallback(
    () => readProject(action, view, { version }),
    [action, view, version],
  );
  return useRequest(request);
}

export function visibleVersions(
  versions: ProjectVersion[],
  { game, loader, channel }: VersionFilters,
) {
  const gameVersion = game.trim();
  return versions.filter(
    (version) =>
      (!gameVersion || version.game_versions?.includes(gameVersion)) &&
      (!loader || version.loaders?.includes(loader)) &&
      (!channel || version.channel === channel),
  );
}

export function useProjectVersions(
  view: string,
  lastOffset: { current: number },
) {
  const load = useCallback(
    async (signal: AbortSignal) => {
      let result = await readProject("versions", view, { offset: 0 });
      while (
        !signal.aborted &&
        result.ok &&
        result.data.next !== null &&
        result.data.next <= lastOffset.current
      ) {
        const next = await readProject("versions", view, {
          offset: result.data.next,
        });
        if (!next.ok) return next;
        result = { ok: true, data: mergeVersions(result.data, next.data) };
      }
      return signal.aborted
        ? { ok: false as const, error: createAppError("PROVIDER_CANCELLED") }
        : result;
    },
    [view, lastOffset],
  );
  const { result, retry } = useRequest(load);
  const [following, setFollowing] = useState<{
    versions: ProjectVersion[];
    next: number | null;
  }>();
  const [moreError, setMoreError] = useState<AppError>();
  const [loadingMore, setLoadingMore] = useState(false);
  const data = following ?? (result?.ok ? result.data : undefined);

  async function loadMore() {
    if (data?.next == null || loadingMore) return;
    setLoadingMore(true);
    setMoreError(undefined);
    const next = await readProject("versions", view, { offset: data.next });
    if (next.ok) {
      lastOffset.current = data.next;
      setFollowing(mergeVersions(data, next.data));
    } else {
      setMoreError(next.error);
    }
    setLoadingMore(false);
  }

  return { result, retry, data, moreError, loadingMore, loadMore };
}

function mergeVersions(
  earlier: { versions: ProjectVersion[] },
  page: { versions: ProjectVersion[]; next: number | null },
) {
  const versions = new Map(
    earlier.versions.map((version) => [sourceIdKey(version.id), version]),
  );
  for (const version of page.versions)
    versions.set(sourceIdKey(version.id), version);
  return { versions: [...versions.values()], next: page.next };
}

export function useProjectFiles(view: string, version: VersionId) {
  const load = useCallback(
    () => readProject("files", view, { version }),
    [view, version],
  );
  return useRequest(load);
}
