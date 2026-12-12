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
    selections: request.roots.map((root, i) => ({
      ...root,
      pin: draft.selections[i]?.pin ?? "none",
    })),
    policy: request.policy,
    relationship_choices: draft.relationshipChoices,
    pins: [],
    removals: request.removals,
  };
}
