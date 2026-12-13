import { useState } from "react";
import { useLocale, useTranslate } from "../../shared/i18n/LocaleProvider";
import type { Profile } from "../../shared/ipc/profiles";
import type { ProfileCardRecoveryState } from "../../shared/ipc/install";
import { ContextPanel, Icon, Tabs } from "../../shared/ui/Spatial";
import { blockedReason, loaderNames } from "./profile-library";
import type { ProfileAction } from "./profile-library";
import { ProfileChanges } from "./ProfileChanges";
import { ProfileLocalContent } from "./ProfileLocalContent";

export function ProfileStatus({
  profile,
  recovery,
}: {
  profile: Profile;
  recovery?: ProfileCardRecoveryState;
}) {
  const t = useTranslate();
  return (
    <span
      className="ui-badge profile-status"
      data-state={
        recovery?.requiresRepair
          ? "needs_repair"
          : recovery
            ? "recovering"
            : profile.state
      }
    >
      <span className="profile-status-dot" aria-hidden="true" />
      {t(recovery?.statusKey ?? `profiles.state.${profile.state}`)}
    </span>
  );
}

export function ProfileCover({ profile }: { profile: Profile }) {
  return (
    <div
      className="profile-cover"
      data-loader={profile.loader}
      aria-hidden="true"
    >
      <span>{[...profile.name][0]?.toLocaleUpperCase()}</span>
    </div>
  );
}

export function ProfileActions({
  profile,
  recovery,
  onAction,
  compact,
  busy = false,
}: {
  profile: Profile;
  recovery?: ProfileCardRecoveryState;
  onAction: (action: ProfileAction, profile: Profile) => void;
  compact?: boolean;
  busy?: boolean;
}) {
  const t = useTranslate();
  const actions: ProfileAction[] = [
    "edit",
    "clone",
    profile.state === "archived" ? "restore" : "archive",
    "delete",
  ];
  return (
    <details
      className="profile-actions"
      name="profile-actions"
      onKeyDown={(event) => {
        if (event.key !== "Escape" || !event.currentTarget.open) return;
        event.preventDefault();
        event.currentTarget.open = false;
        event.currentTarget.querySelector("summary")?.focus();
      }}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget))
          event.currentTarget.open = false;
      }}
    >
      <summary aria-label={`${t("profiles.actions")} · ${profile.name}`}>
        {compact ? <span aria-hidden="true">···</span> : t("profiles.actions")}
      </summary>
      <div className="profile-action-menu ui-surface">
        {actions.map((action) => {
          const reason = busy
            ? "local.mutationPending"
            : blockedReason(action, profile, recovery);
          return (
            <div key={action}>
              <button
                type="button"
                disabled={Boolean(reason)}
                data-action={action}
                onClick={(event) => {
                  const menu = event.currentTarget.closest("details");
                  menu?.querySelector("summary")?.focus();
                  if (menu) menu.open = false;
                  onAction(action, profile);
                }}
              >
                {t(`profiles.action.${action}`)}
              </button>
              {reason && <small>{t(reason)}</small>}
            </div>
          );
        })}
      </div>
    </details>
  );
}

type WorkspaceTab = "overview" | "settings" | "local" | "updates";

export function ProfileWorkspace({
  profile,
  recovery,
  onAction,
  visible,
}: {
  profile: Profile;
  recovery?: ProfileCardRecoveryState;
  onAction: (action: ProfileAction, profile: Profile) => void;
  visible: boolean;
}) {
  const t = useTranslate();
  const [tab, setTab] = useState<WorkspaceTab>("overview");
  const [localBusy, setLocalBusy] = useState(false);
  const [applying, setApplying] = useState(false);
  const unavailable = t("profiles.defaultValue");
  const editBlocked = blockedReason("edit", profile, recovery);

  return (
    <>
      <section
        className="profile-hero ui-surface"
        aria-labelledby="profile-title"
      >
        <ProfileCover profile={profile} />
        <div className="profile-hero-copy">
          <h2 id="profile-title">{profile.name}</h2>
          <div className="profile-hero-meta">
            <span>
              Minecraft {profile.game_version} · {loaderNames[profile.loader]}
            </span>
            <ProfileStatus profile={profile} recovery={recovery} />
          </div>
        </div>
        <ProfileActions
          profile={profile}
          recovery={recovery}
          onAction={onAction}
          busy={localBusy || applying}
        />
      </section>
      <div
        className="profile-workspace-grid"
        data-local={tab === "local" || tab === "updates"}
      >
        <section
          className="ui-surface profile-workspace-body"
          aria-label={t("profiles.workspace")}
        >
          <Tabs<WorkspaceTab>
            label={t("profiles.workspace")}
            active={tab}
            onChange={setTab}
            items={[
              {
                value: "overview",
                label: t("overview"),
                panel: (
                  <div className="profile-tab-content">
                    <h3>{t("profiles.description")}</h3>
                    <p className="profile-description">
                      {profile.description || t("profiles.noDescription")}
                    </p>
                    <dl className="profile-facts">
                      <div>
                        <dt>{t("profiles.created")}</dt>
                        <dd>
                          <ProfileDate value={profile.created_at} />
                        </dd>
                      </div>
                      <div>
                        <dt>{t("profiles.updated")}</dt>
                        <dd>
                          <ProfileDate value={profile.updated_at} />
                        </dd>
                      </div>
                    </dl>
                  </div>
                ),
              },
              {
                value: "settings",
                label: t("settings"),
                panel: (
                  <div className="profile-tab-content">
                    <dl className="profile-facts">
                      <div>
                        <dt>{t("profiles.java")}</dt>
                        <dd>{profile.java_selection ?? unavailable}</dd>
                      </div>
                      <div>
                        <dt>{t("profiles.memory")}</dt>
                        <dd>{profile.jvm_memory_mb ?? unavailable}</dd>
                      </div>
                      <div>
                        <dt>{t("profiles.account")}</dt>
                        <dd>{profile.account_ref ?? unavailable}</dd>
                      </div>
                      <div>
                        <dt>{t("profiles.resolution")}</dt>
                        <dd>
                          {profile.resolution
                            ? `${profile.resolution.width} × ${profile.resolution.height}`
                            : unavailable}
                        </dd>
                      </div>
                      <div>
                        <dt>{t("profiles.icon")}</dt>
                        <dd>{profile.icon ?? unavailable}</dd>
                      </div>
                      <div>
                        <dt>{t("profiles.jvmArgsLabel")}</dt>
                        <dd>{profile.jvm_args.join("\n") || unavailable}</dd>
                      </div>
                    </dl>
                    <button
                      type="button"
                      disabled={Boolean(editBlocked) || localBusy || applying}
                      onClick={() => onAction("edit", profile)}
                    >
                      {t("profiles.action.edit")}
                    </button>
                    {editBlocked && (
                      <p className="profile-hint">{t(editBlocked)}</p>
                    )}
                  </div>
                ),
              },
              {
                value: "local",
                label: t("catalogLocal"),
                panel: (
                  <ProfileLocalContent
                    profile={profile}
                    recovery={recovery}
                    onBusy={setLocalBusy}
                    active={visible && tab === "local" && !applying}
                  />
                ),
              },
              {
                value: "updates",
                label: t("profiles.updates"),
                panel: (
                  <ProfileChanges
                    profile={profile}
                    active={visible && tab === "updates"}
                    blocked={!!editBlocked || localBusy}
                    onApplying={setApplying}
                  />
                ),
              },
            ]}
          />
        </section>
        <ContextPanel
          className="profile-inspector"
          hidden={tab === "local" || tab === "updates"}
          aria-labelledby="profile-environment-title"
        >
          <h3 id="profile-environment-title">
            <Icon name="layers" />
            {t("profiles.environment")}
          </h3>
          <dl className="profile-facts">
            <div>
              <dt>Minecraft</dt>
              <dd>{profile.game_version}</dd>
            </div>
            <div>
              <dt>{t("profiles.loader")}</dt>
              <dd>{loaderNames[profile.loader]}</dd>
            </div>
            <div>
              <dt>{t("profiles.loaderVersion")}</dt>
              <dd>{profile.loader_version ?? unavailable}</dd>
            </div>
          </dl>
          {recovery?.lockReasonKey && (
            <p role="status">{t(recovery.lockReasonKey)}</p>
          )}
          {profile.state === "needs_repair" && (
            <p>{t("profiles.repairHint")}</p>
          )}
          <div className="profile-launch">
            <button
              type="button"
              disabled
              aria-describedby="profile-launch-hint"
            >
              {t("profiles.launch")}
            </button>
            <p id="profile-launch-hint" className="profile-hint">
              {t("profiles.launchUnavailable")}
            </p>
          </div>
        </ContextPanel>
      </div>
    </>
  );
}

function ProfileDate({ value }: { value: string }) {
  const locale = useLocale();
  const date = new Date(value);
  return (
    <time dateTime={value}>
      {Number.isNaN(date.valueOf())
        ? value
        : date.toLocaleDateString(locale, { dateStyle: "medium" })}
    </time>
  );
}
