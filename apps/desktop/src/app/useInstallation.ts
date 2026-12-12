import { useEffect, useRef, useState } from "react";
import {
  getBuildDraft,
  listProfileWorlds,
  saveBuildDraft,
  type PersistentDraft,
} from "../shared/ipc/drafts";

import type { Profile } from "../shared/ipc/profiles";
import type { InstallTransactionView } from "../shared/ipc/updates";
import {
  applyInstallation,
  cancelInstallation,
} from "../shared/ipc/installation";
import {
  createInitialDraftState,
  retargetDraft,
  useDraftPreview,
} from "./draft-preview";
import { draftInput } from "./CatalogTarget";

export function restoreScope(
  profile?: Pick<Profile, "id" | "game_version" | "loader" | "loader_version">,
  stored?: PersistentDraft,
  changed = false,
) {
  const base = retargetDraft(createInitialDraftState(), profile);
  if (!stored) return base;
  if (
    stored.profile_id !== base.profileId ||
    stored.pins.length ||
    stored.java_version
  )
    throw Error("Unsupported scope");
  const loader =
    typeof stored.loader === "string"
      ? stored.loader
      : stored.loader.other === "vanilla"
        ? ("vanilla" as const)
        : null;
  if (!loader) throw Error("Unsupported loader");
  const reset =
    (!!profile && stored.side !== "client") ||
    changed ||
    (!!profile &&
      (loader !== profile.loader ||
        stored.game_version !== profile.game_version ||
        stored.loader_version !== profile.loader_version));
  return {
    ...base,
    revision: reset ? base.revision : stored.draft_revision,
    gameVersion: profile?.game_version ?? stored.game_version,
    loader: profile?.loader ?? loader,
    side: reset ? base.side : stored.side,
    datapackWorld: reset ? "" : (stored.datapack_world ?? ""),
    policy: stored.policy,
    relationshipChoices: reset ? [] : stored.relationship_choices,
    removals: reset ? [] : stored.removals,
    selections: stored.selections.map((s) => ({
      ...s,
      kind: s.kind ?? null,
      file: s.file ?? null,
      title: s.project.source + " / " + String(s.project.id),
      versionLabel: String(s.version.id),
      filename: s.file?.external_file ?? null,
    })),
  };
}
interface Session {
  key: string;
  expected: string | null;
  queued: string;
  failed: boolean;
}
export function useInstallation(profile?: Profile) {
  const key = JSON.stringify([profile?.id, profile?.revision]);
  const [session, setSession] = useState<Session>();
  const [reload, setReload] = useState(0);
  const [failed, setFailed] = useState(false);
  const [saved, setSaved] = useState("");
  const [worlds, setWorlds] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [view, setView] = useState<InstallTransactionView>();
  const [outcome, setOutcome] = useState<
    "done" | "error" | "cancelled" | "needs_repair"
  >();
  const [cancelFailed, setCancelFailed] = useState(false);
  const lock = useRef<string | null>(null);
  const queue = useRef(Promise.resolve());
  const ready = session?.key === key;
  const model = useDraftPreview(undefined, !ready || busy, saved);
  const { restoreDraft, draft, plan } = model;
  useEffect(() => {
    let active = true;
    setSession(undefined);
    setFailed(false);
    setWorlds([]);
    setOutcome(undefined);
    setView(undefined);
    void queue.current.then(async () => {
      if (!active) return;
      setFailed(false);
      const result = await getBuildDraft(profile?.id);
      if (!active) return;
      if (
        !result.ok ||
        !(result.data.status === "loaded" || result.data.status === "not_found")
      ) {
        setFailed(true);
        return;
      }
      const found = result.data.status === "loaded" ? result.data : undefined;
      try {
        const restored = restoreScope(
          profile,
          found?.draft,
          found?.profile_revision_changed,
        );
        const expected = found?.draft.draft_revision ?? null;
        const initial = expected ?? restored.revision;
        restoreDraft(restored);
        setSaved(initial);
        setSession({ key, expected, queued: initial, failed: false });
      } catch {
        setFailed(true);
        return;
      }
      if (profile) {
        const result = await listProfileWorlds(profile.id);
        if (active && result.ok)
          setWorlds(
            result.data.worlds
              .filter((w) => w.status === "valid")
              .map((w) => w.name),
          );
      }
    });
    return () => {
      active = false;
    };
  }, [key, profile, reload, restoreDraft]);
  useEffect(() => {
    if (
      !ready ||
      busy ||
      session.failed ||
      session.queued === draft.revision ||
      !draft.gameVersion.trim()
    )
      return;
    if (draft.selections.length || draft.removals.length) setOutcome(undefined);
    session.queued = draft.revision;
    const input = draftInput(draft);
    queue.current = queue.current.then(async () => {
      if (session.failed) return;
      const result = await saveBuildDraft(input, session.expected);
      if (
        !result.ok ||
        result.data.draft_revision !== draft.revision ||
        result.data.profile_id !== draft.profileId
      ) {
        session.failed = true;
        setFailed(true);
        return;
      }
      session.expected = draft.revision;
      setSaved(draft.revision);
    });
  }, [ready, busy, session, draft]);
  const canApply =
    ready &&
    !failed &&
    !busy &&
    saved === draft.revision &&
    !!profile &&
    !!plan?.plan_id &&
    plan.revision === draft.revision &&
    model.status === "ready" &&
    !model.recalculating &&
    plan.status === "fully_resolved";
  async function apply(id: string) {
    if (lock.current || !canApply || !profile || !plan || plan.plan_id !== id)
      return;
    lock.current = id;
    setBusy(true);
    setView(undefined);
    setCancelFailed(false);
    setOutcome(undefined);
    let phase = "";
    const result = await applyInstallation(
      { plan_id: id, profile_id: profile.id, expected: plan.freshness },
      (v) => {
        phase = v.phase;
        setView(v);
      },
    );
    if (result.ok) {
      model.clearDraft();
      setOutcome("done");
    } else
      setOutcome(
        phase === "needs_repair" || result.error.code === "PROFILE_NEEDS_REPAIR"
          ? "needs_repair"
          : phase === "cancelled" || result.error.code === "PROVIDER_CANCELLED"
            ? "cancelled"
            : "error",
      );
    window.dispatchEvent(new Event("modhub:installation-settled"));
    lock.current = null;
    setBusy(false);
  }
  async function cancel() {
    if (
      lock.current &&
      view?.cancellable &&
      !(await cancelInstallation(lock.current, view.transaction_id))
    )
      setCancelFailed(true);
  }
  return {
    model,
    profile,
    ready,
    busy,
    canApply,
    apply,
    cancel,
    cancelFailed,
    view,
    outcome,
    failed,
    worlds,
    saved: saved === draft.revision,
    reload: () => setReload((n) => n + 1),
  };
}
export type Installation = ReturnType<typeof useInstallation>;
