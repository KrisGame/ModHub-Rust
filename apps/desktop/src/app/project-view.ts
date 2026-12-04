import { useCallback, useState } from "react";
import type { AppError } from "../shared/ipc/app-error";
import type { ProjectId } from "../shared/ipc/catalog";
import { openProject, readProject } from "../shared/ipc/project";
import type { ProjectVersion, VersionId } from "../shared/ipc/project";
import { useRequest } from "../shared/ui/useRequest";
import { sourceIdKey } from "../shared/ipc/catalog";

type VersionFilters = { game: string; loader: string; channel: string };

export function useProjectSource(project: ProjectId) {
  const load = useCallback(
    async (signal: AbortSignal) => {
      const view = crypto.randomUUID();
      const result = await openProject(view, project, signal);
      return result.ok
        ? { ok: true as const, data: { ...result.data, view } }
        : result;
    },
    [project],
  );
  return useRequest(load);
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

export function useProjectVersions(view: string) {
  const load = useCallback(
    () => readProject("versions", view, { offset: 0 }),
    [view],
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
      const known = new Set(
        data.versions.map((version) => sourceIdKey(version.id)),
      );
      const added = next.data.versions.filter(
        (version) => !known.has(sourceIdKey(version.id)),
      );
      setFollowing({
        versions: [...data.versions, ...added],
        next: next.data.next,
      });
    } else {
      setMoreError(next.error);
    }
    setLoadingMore(false);
  }

  return { result, retry, data, moreError, loadingMore, loadMore };
}

export function useProjectFiles(view: string, version: VersionId) {
  const load = useCallback(
    () => readProject("files", view, { version }),
    [view, version],
  );
  return useRequest(load);
}
