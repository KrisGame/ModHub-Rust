import { useLayoutEffect, useRef, useState } from "react";
import type { FormEvent } from "react";
import { useTranslate } from "../../shared/i18n/LocaleProvider";
import { createAppError } from "../../shared/ipc/app-error";
import type { AppError } from "../../shared/ipc/app-error";
import { createProfile } from "../../shared/ipc/profiles";
import type {
  Profile,
  CreateProfileInput,
  ProfileLoader,
} from "../../shared/ipc/profiles";
import { ErrorState } from "../../shared/ui/RequestStatus";
import { Dialog } from "../../shared/ui/Spatial";
import {
  executeProfileAction,
  loaderNames,
  loaders,
  requiresRecoveryConsent,
} from "./profile-library";
import type { ProfileAction } from "./profile-library";
import type { TranslationKey } from "../../shared/i18n/messages";

export type ProfileDialogRequest =
  { action: "create" } | { action: ProfileAction; profile: Profile };

function metadataFrom(fields: FormData) {
  const text = (name: string) => String(fields.get(name) ?? "");
  const optional = (name: string) => text(name).trim() || null;
  const width = optional("width");
  const height = optional("height");
  if (Boolean(width) !== Boolean(height)) return null;
  const memory = optional("jvm_memory_mb");
  return {
    name: text("name"),
    description: text("description"),
    icon: optional("icon"),
    java_selection: optional("java_selection"),
    account_ref: optional("account_ref"),
    jvm_memory_mb: memory === null ? null : Number(memory),
    jvm_args: text("jvm_args")
      .split(/\r?\n/)
      .filter((arg) => arg.trim()),
    resolution:
      width && height ? { width: Number(width), height: Number(height) } : null,
  } satisfies Omit<
    CreateProfileInput,
    "game_version" | "loader" | "loader_version"
  >;
}

function MetadataFields({ profile }: { profile?: Profile }) {
  const t = useTranslate();
  return (
    <>
      <label>
        {t("profiles.description")}
        <textarea
          name="description"
          rows={2}
          defaultValue={profile?.description}
        />
      </label>
      <details className="profile-advanced">
        <summary>{t("profiles.advanced")}</summary>
        <div className="profile-fields">
          <label>
            {t("profiles.icon")}
            <input name="icon" defaultValue={profile?.icon ?? ""} />
          </label>
          <label>
            {t("profiles.java")}
            <input
              name="java_selection"
              defaultValue={profile?.java_selection ?? ""}
            />
          </label>
          <label>
            {t("profiles.account")}
            <input
              name="account_ref"
              defaultValue={profile?.account_ref ?? ""}
            />
          </label>
          <label>
            {t("profiles.memory")}
            <input
              type="number"
              name="jvm_memory_mb"
              min={256}
              max={131072}
              defaultValue={profile?.jvm_memory_mb ?? ""}
            />
          </label>
          <label>
            {t("profiles.width")}
            <input
              type="number"
              name="width"
              min={320}
              max={15360}
              defaultValue={profile?.resolution?.width ?? ""}
            />
          </label>
          <label>
            {t("profiles.height")}
            <input
              type="number"
              name="height"
              min={240}
              max={8640}
              defaultValue={profile?.resolution?.height ?? ""}
            />
          </label>
        </div>
        <label>
          {t("profiles.jvmArgs")}
          <textarea
            name="jvm_args"
            rows={2}
            defaultValue={profile?.jvm_args.join("\n")}
          />
        </label>
      </details>
    </>
  );
}

export function ProfileDialog({
  request,
  blocked,
  onDismiss,
  onResult,
  onConflict,
}: {
  request: ProfileDialogRequest;
  blocked?: TranslationKey;
  onDismiss: () => void;
  onResult: (
    request: ProfileDialogRequest,
    id: string,
    navigate: boolean,
  ) => void;
  onConflict: (error: AppError, current: boolean) => void;
}) {
  const t = useTranslate();
  const dialog = useRef<HTMLDialogElement>(null);
  const mounted = useRef(false);
  const pending = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<AppError>();
  const [resolutionError, setResolutionError] = useState(false);
  const [loader, setLoader] = useState<ProfileLoader>("vanilla");
  const action = request.action;
  const profile = action === "create" ? undefined : request.profile;
  const metadataForm = action === "create" || action === "edit";
  const irreversible = action === "delete";

  useLayoutEffect(() => {
    const element = dialog.current;
    element?.showModal();
    mounted.current = true;
    return () => {
      mounted.current = false;
      element?.close();
    };
  }, []);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (pending.current || blocked) return;
    const fields = new FormData(event.currentTarget);
    const metadata = metadataFrom(fields);
    if (!metadata) {
      setResolutionError(true);
      return;
    }
    pending.current = true;
    setBusy(true);
    setError(undefined);
    setResolutionError(false);
    try {
      const result =
        request.action === "create"
          ? await createProfile({
              ...metadata,
              game_version: String(fields.get("game_version") ?? ""),
              loader,
              loader_version:
                String(fields.get("loader_version") ?? "").trim() || null,
            })
          : await executeProfileAction(
              request.action,
              request.profile,
              fields,
              metadata,
            );
      if (result.ok) {
        onResult(request, result.data.id, mounted.current);
      } else if (
        [
          "PROFILE_REVISION_MISMATCH",
          "PROFILE_LOCKED",
          "PROFILE_INVALID_STATE",
          "PROFILE_NOT_FOUND",
          "PROFILE_NEEDS_REPAIR",
        ].includes(result.error.code)
      ) {
        onConflict(result.error, mounted.current);
      } else if (mounted.current) {
        setError(result.error);
      }
    } catch {
      if (mounted.current) setError(createAppError("UI_FAILURE"));
    } finally {
      pending.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  return (
    <Dialog
      ref={dialog}
      title={t(`profiles.action.${action}`)}
      onCancel={(event) => {
        event.preventDefault();
        if (!pending.current) onDismiss();
      }}
    >
      <form
        className="profile-form"
        onSubmit={(event) => void submit(event)}
        aria-busy={busy}
      >
        {profile && <p className="profile-dialog-target">{profile.name}</p>}
        <fieldset disabled={busy}>
          {(metadataForm || action === "clone") && (
            <label>
              {t("profiles.name")}
              <input
                name="name"
                required
                defaultValue={action === "edit" ? profile?.name : ""}
                autoFocus
              />
            </label>
          )}
          {action === "create" && (
            <>
              <p className="profile-hint">{t("profiles.manualVersions")}</p>
              <div className="profile-fields">
                <label>
                  Minecraft
                  <input name="game_version" required placeholder="1.21.1" />
                </label>
                <label>
                  {t("profiles.loader")}
                  <select
                    value={loader}
                    onChange={(event) =>
                      setLoader(event.target.value as ProfileLoader)
                    }
                  >
                    {loaders.map((item) => (
                      <option value={item} key={item}>
                        {loaderNames[item]}
                      </option>
                    ))}
                  </select>
                </label>
                {loader !== "vanilla" && (
                  <label>
                    {t("profiles.loaderVersion")}
                    <input name="loader_version" />
                  </label>
                )}
              </div>
            </>
          )}
          {metadataForm && <MetadataFields profile={profile} />}
          {action === "clone" && (
            <>
              <p className="profile-hint">{t("profiles.cloneHint")}</p>
              {(
                ["copy_worlds", "copy_config", "copy_screenshots"] as const
              ).map((field) => (
                <label className="profile-check" key={field}>
                  <input type="checkbox" name={field} />
                  {t(`profiles.${field}`)}
                </label>
              ))}
            </>
          )}
          {action === "archive" && <p>{t("profiles.archiveHint")}</p>}
          {action === "restore" && <p>{t("profiles.restoreHint")}</p>}
          {irreversible && (
            <>
              <p>{t("profiles.deleteHint")}</p>
              <label className="profile-check">
                <input type="checkbox" name="confirm_delete" required />
                {t("profiles.confirmDelete")}
              </label>
              {profile && requiresRecoveryConsent(profile) && (
                <label className="profile-check">
                  <input type="checkbox" name="confirm_recovery" required />
                  {t("profiles.confirmRecovery")}
                </label>
              )}
            </>
          )}
        </fieldset>
        {blocked && <p role="status">{t(blocked)}</p>}
        {resolutionError && <p role="alert">{t("profiles.resolutionError")}</p>}
        {error && <ErrorState error={error} />}
        <div className="ui-dialog-actions">
          <button
            type="button"
            disabled={busy}
            onClick={onDismiss}
            autoFocus={!metadataForm && action !== "clone"}
          >
            {t("previewCancel")}
          </button>
          <button
            className={irreversible ? "profile-danger" : "profile-primary"}
            disabled={busy || Boolean(blocked)}
          >
            {t(
              busy
                ? "profiles.saving"
                : action === "edit"
                  ? "profiles.save"
                  : `profiles.action.${action}`,
            )}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
