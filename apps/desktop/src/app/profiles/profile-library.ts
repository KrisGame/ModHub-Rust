import { createAppError } from "../../shared/ipc/app-error";
import type { TranslationKey } from "../../shared/i18n/messages";
import {
  archiveProfile,
  cloneProfile,
  deleteProfile,
  getProfile,
  restoreProfile,
  updateProfile,
} from "../../shared/ipc/profiles";
import type { Profile, CreateProfileInput } from "../../shared/ipc/profiles";
import type { ProfileCardRecoveryState } from "../../shared/ipc/install";

export const loaders = [
  "vanilla",
  "fabric",
  "forge",
  "neo_forge",
  "quilt",
] as const;
export const loaderNames = {
  vanilla: "Vanilla",
  fabric: "Fabric",
  forge: "Forge",
  neo_forge: "NeoForge",
  quilt: "Quilt",
} as const;

export type ProfileAction = "edit" | "clone" | "archive" | "restore" | "delete";
export type LibraryFilter = "all" | "active" | "archived";
export type LibrarySort = "updated" | "name" | "created";

export function selectProfiles(
  profiles: readonly Profile[],
  query: string,
  filter: LibraryFilter,
  sort: LibrarySort,
  locale: string,
) {
  const name = query.trim().toLocaleLowerCase(locale);
  const collator = new Intl.Collator(locale, {
    numeric: true,
    sensitivity: "base",
  });
  return profiles
    .filter(
      (profile) =>
        (filter === "all" ||
          (profile.state === "archived") === (filter === "archived")) &&
        profile.name.toLocaleLowerCase(locale).includes(name),
    )
    .sort((left, right) => {
      if (sort === "updated" && left.updated_at !== right.updated_at) {
        return right.updated_at.localeCompare(left.updated_at);
      }
      if (sort === "created" && left.created_at !== right.created_at) {
        return right.created_at.localeCompare(left.created_at);
      }
      return (
        collator.compare(left.name, right.name) ||
        left.id.localeCompare(right.id)
      );
    });
}

export function blockedReason(
  action: ProfileAction,
  profile: Profile,
  recovery?: ProfileCardRecoveryState,
): TranslationKey | undefined {
  if (recovery?.isLocked) {
    // The backend permits explicit disposal of retained recovery data.
    if (!(
      action === "delete" &&
      profile.state === "needs_repair" &&
      recovery.status === "needs_repair"
    )) {
      return recovery.lockReasonKey ?? recovery.statusKey;
    }
  }
  if (action === "clone" && profile.state === "needs_repair") {
    return "install.lock.needs_repair";
  }
  switch (profile.state) {
    case "installing":
    case "running":
      return `install.lock.${profile.state}`;
    case "deleting":
      return action === "delete" ? undefined : "install.lock.deleting";
    case "archived":
      return action === "edit" || action === "archive"
        ? "profiles.state.archived"
        : undefined;
    default:
      return action === "restore" ? "error.profile_invalid_state" : undefined;
  }
}

export function requiresRecoveryConsent(profile: Profile) {
  return profile.state === "needs_repair";
}

export async function executeProfileAction(
  action: ProfileAction,
  profile: Profile,
  fields: FormData,
  metadata: Omit<
    CreateProfileInput,
    "game_version" | "loader" | "loader_version"
  >,
) {
  const revision = { id: profile.id, expected_revision: profile.revision };
  switch (action) {
    case "edit":
      return updateProfile({ ...metadata, ...revision });
    case "clone": {
      // Check the displayed state early. Rust rechecks the revision under lock.
      const current = await getProfile(profile.id);
      if (!current.ok) return current;
      if (
        current.data.revision !== profile.revision ||
        current.data.state !== profile.state
      ) {
        return {
          ok: false as const,
          error: createAppError("PROFILE_REVISION_MISMATCH"),
        };
      }
      return cloneProfile({
        source_id: profile.id,
        expected_revision: profile.revision,
        name: String(fields.get("name") ?? ""),
        copy_worlds: fields.has("copy_worlds"),
        copy_config: fields.has("copy_config"),
        copy_screenshots: fields.has("copy_screenshots"),
      });
    }
    case "archive":
      return archiveProfile(revision);
    case "restore":
      return restoreProfile(revision);
    case "delete": {
      const confirmed = fields.has("confirm_delete");
      const recoveryConfirmed =
        requiresRecoveryConsent(profile) && fields.has("confirm_recovery");
      if (
        !confirmed ||
        (requiresRecoveryConsent(profile) && !recoveryConfirmed)
      ) {
        return { ok: false as const, error: createAppError("INVALID_REQUEST") };
      }
      return deleteProfile(
        { ...revision, confirm: confirmed },
        recoveryConfirmed,
      );
    }
  }
}
