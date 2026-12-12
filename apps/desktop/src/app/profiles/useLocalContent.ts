import { useCallback, useEffect, useRef, useState } from "react";
import type { AppError } from "../../shared/ipc/app-error";
import { getProfileSnapshot, listProfileWorlds } from "../../shared/ipc/drafts";
import type { ProfileWorlds } from "../../shared/ipc/drafts";
import {
  onLocalContentChanged,
  watchProfileContent,
} from "../../shared/ipc/local-content";
import type { LocalContentChange } from "../../shared/ipc/local-content";
import type { ProfileInstalledSnapshotDto } from "../../shared/ipc/preview";

// Rust owns a single watcher. Serialize registration and exact-ID cleanup
// across tab switches, profile changes and React effect restarts.
let watcherQueue = Promise.resolve();
function withWatcher(work: () => Promise<void>) {
  watcherQueue = watcherQueue.then(work, work);
}

export function acceptsChange(
  current: LocalContentChange,
  next: LocalContentChange,
) {
  return (
    current.profile_id === next.profile_id &&
    current.watch_id === next.watch_id &&
    next.generation > current.generation
  );
}

interface ContentRead {
  snapshot?: ProfileInstalledSnapshotDto;
  worlds?: ProfileWorlds;
  snapshotError?: AppError;
  worldsError?: AppError;
  watcherUnavailable: boolean;
  loading: boolean;
  checkedGeneration: number;
}

export function useLocalContent(
  profileId: string,
  active: boolean,
  profileStamp: string,
) {
  const request = useRef<() => void>(undefined);
  const generation = useRef(0);
  const [read, setRead] = useState<ContentRead>({
    loading: true,
    watcherUnavailable: false,
    checkedGeneration: -1,
  });
  const refresh = useCallback(() => request.current?.(), []);

  useEffect(() => {
    if (!active) return;
    let disposed = false;
    let started = false;
    let inFlight = false;
    let pending = false;
    let watch: LocalContentChange | undefined;
    let unlisten: (() => void) | undefined;
    let live = false;
    let initialEvent: LocalContentChange | undefined;
    let retryStale = true;

    async function readPending() {
      if (!started || inFlight || disposed) return;
      inFlight = true;
      while (pending && !disposed) {
        pending = false;
        const checkedGeneration = generation.current;
        const [snapshot, worlds] = await Promise.all([
          getProfileSnapshot(profileId),
          listProfileWorlds(profileId),
        ]);
        if (disposed || checkedGeneration !== generation.current) continue;
        if (snapshot.ok && snapshot.data.stale && retryStale) {
          retryStale = false;
          pending = true;
          continue;
        }
        setRead((previous) => ({
          snapshot:
            snapshot.ok && snapshot.data.profile_id === profileId
              ? snapshot.data
              : previous.snapshot,
          worlds: worlds.ok ? worlds.data : previous.worlds,
          snapshotError: snapshot.ok ? undefined : snapshot.error,
          worldsError: worlds.ok ? undefined : worlds.error,
          watcherUnavailable: !live || Boolean(watch?.unavailable),
          loading: false,
          checkedGeneration,
        }));
      }
      inFlight = false;
    }

    function invalidate() {
      if (disposed) return;
      generation.current += 1;
      retryStale = true;
      pending = true;
      setRead((previous) =>
        previous.loading ? previous : { ...previous, loading: true },
      );
      void readPending();
    }

    function onChange(event: LocalContentChange) {
      if (disposed || event.profile_id !== profileId) return;
      if (!watch) {
        initialEvent = event;
      } else if (acceptsChange(watch, event)) {
        watch = event;
        invalidate();
      }
    }

    function onFocus() {
      if (document.visibilityState === "visible") invalidate();
    }

    request.current = invalidate;
    invalidate();
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onFocus);
    withWatcher(async () => {
      if (disposed) return;
      try {
        unlisten = await onLocalContentChanged(onChange);
        if (disposed) return;
        const response = await watchProfileContent(profileId);
        if (response.ok && response.data) {
          watch = response.data;
          live = true;
          if (initialEvent) onChange(initialEvent);
        }
      } catch {
        // A manual refresh and window focus still reconcile with the backend.
      } finally {
        started = true;
        void readPending();
      }
    });
    return () => {
      disposed = true;
      generation.current += 1;
      request.current = undefined;
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onFocus);
      withWatcher(async () => {
        unlisten?.();
        if (watch) await watchProfileContent(null, watch.watch_id);
      });
    };
  }, [active, profileId]);

  useEffect(() => {
    refresh();
  }, [profileStamp, refresh]);

  return { ...read, refresh, generation };
}
