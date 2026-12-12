import { useRef, useState } from "react";
import { getBuildDraft, saveBuildDraft } from "../shared/ipc/drafts";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import { Dialog } from "../shared/ui/Spatial";
import { buildPreviewRequest, type DraftState } from "./draft-preview";
import type { Profile } from "../shared/ipc/profiles";
import type { Filters, Card } from "../shared/ipc/catalog";

type Environment = Pick<Profile, "game_version" | "loader">;
export function targetFilters(
  filters: Filters,
  profile?: Environment,
): Filters {
  if (!profile) return filters;
  const mods =
    !filters.kind || filters.kind === "mod" || filters.kind === "modpack";
  return {
    ...filters,
    gameVersion: profile.game_version,
    loader: mods && profile.loader !== "vanilla" ? profile.loader : undefined,
  };
}

export function metadataHint(card: Card, profile: Environment) {
  const mods = card.kind === "mod" || card.kind === "modpack";
  const checks = [
    card.gameVersions?.length
      ? card.gameVersions.includes(profile.game_version)
      : undefined,
  ];
  if (mods && profile.loader !== "vanilla")
    checks.push(
      card.loaders?.length ? card.loaders.includes(profile.loader) : undefined,
    );
  return checks.includes(false)
    ? "discoveryDifferent"
    : checks.includes(undefined)
      ? "discoveryUnknown"
      : "discoveryMatch";
}

export function draftInput(draft: DraftState) {
  const request = buildPreviewRequest(draft);
  return {
    profile_id: request.profile_id,
    draft_revision: request.revision,
    game_version: request.game_version,
    loader: request.loader,
    loader_version: request.loader_version,
    side: request.side,
    datapack_world: request.datapack_world,
    selections: request.roots,
    policy: request.policy,
    relationship_choices: request.relationship_choices,
    pins: [],
    removals: request.removals,
  };
}

export function SaveDraft({ draft }: { draft: DraftState }) {
  const t = useTranslate();
  const dialog = useRef<HTMLDialogElement>(null);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<{ revision: string; ok: boolean }>();
  async function save(replace: boolean) {
    setBusy(true);
    setResult(undefined);
    const revision = draft.revision;
    try {
      if (!replace) {
        const previous = await getBuildDraft(draft.profileId);
        if (
          !previous.ok ||
          !["loaded", "not_found"].includes(previous.data.status)
        ) {
          setResult({ revision, ok: false });
          return;
        }
        if (previous.data.status === "loaded") {
          dialog.current?.showModal();
          return;
        }
      }
      const response = await saveBuildDraft(draftInput(draft));
      setResult({ revision, ok: response.ok });
    } finally {
      setBusy(false);
    }
  }
  return (
    <>
      <button
        disabled={busy || !draft.selections.length || !draft.gameVersion.trim()}
        onClick={() => void save(false)}
      >
        {t("discoverySave")}
      </button>
      {result?.revision === draft.revision && (
        <span role="status">
          {t(result.ok ? "discoverySaved" : "discoverySaveError")}
        </span>
      )}
      <Dialog ref={dialog} title={t("discoveryReplace")}>
        <button onClick={() => dialog.current?.close()}>
          {t("previewCancel")}
        </button>
        <button
          onClick={() => {
            dialog.current?.close();
            void save(true);
          }}
        >
          {t("discoverySave")}
        </button>
      </Dialog>
    </>
  );
}
