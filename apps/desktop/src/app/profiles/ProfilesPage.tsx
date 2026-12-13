import { useEffect, useCallback, useMemo, useState } from "react";
import { useLocale, useTranslate } from "../../shared/i18n/LocaleProvider";
import type { AppError } from "../../shared/ipc/app-error";
import { getProfile, listProfiles } from "../../shared/ipc/profiles";
import type { Profile } from "../../shared/ipc/profiles";
import { ErrorState, LoadingState } from "../../shared/ui/RequestStatus";
import { EmptyState, Icon, SearchInput } from "../../shared/ui/Spatial";
import { useRequest } from "../../shared/ui/useRequest";
import { ProfileDialog } from "./ProfileDialog";
import type { ProfileDialogRequest } from "./ProfileDialog";
import {
  ProfileActions,
  ProfileCover,
  ProfileStatus,
  ProfileWorkspace,
} from "./ProfileWorkspace";
import { blockedReason, loaderNames, selectProfiles } from "./profile-library";
import type {
  LibraryFilter,
  LibrarySort,
  ProfileAction,
} from "./profile-library";
import { useProfileRecovery } from "./useProfileRecovery";
import "./profiles.css";

type View = "cards" | "list";
const filters = ["all", "active", "archived"] as const;
const sorts = ["updated", "name", "created"] as const;
const views = ["cards", "list"] as const;
const profileRoute = (id: string) => `#profiles/${id}`;

export function ProfilesPage({
  visible,
  profileId,
}: {
  visible: boolean;
  profileId: string | null;
}) {
  const t = useTranslate();
  const locale = useLocale();
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<LibraryFilter>("active");
  const [sort, setSort] = useState<LibrarySort>("updated");
  const [view, setView] = useState<View>("cards");
  const [selected, setSelected] = useState<string>();
  const [epoch, setEpoch] = useState(0);
  const [notice, setNotice] = useState<AppError>();
  const [dialog, setDialog] = useState<{
    route: string;
    request: ProfileDialogRequest;
  }>();
  const refresh = useCallback(() => setEpoch((value) => value + 1), []);
  useEffect(() => {
    window.addEventListener("modhub:installation-settled", refresh);
    return () =>
      window.removeEventListener("modhub:installation-settled", refresh);
  }, [refresh]);
  const recovery = useProfileRecovery(refresh);

  const libraryActive = visible && profileId === null;
  const route = profileId === null ? "#profiles" : profileRoute(profileId);
  const activeDialog =
    visible && dialog?.route === route ? dialog.request : undefined;
  if (visible && profileId !== null && selected !== profileId) {
    setSelected(profileId);
  }
  if (dialog && !activeDialog) setDialog(undefined);

  const readLibrary = useCallback(async () => {
    return libraryActive ? listProfiles(true) : null;
  }, [libraryActive]);
  const workspaceId = visible ? profileId : selected;
  const readWorkspace = useCallback(async () => {
    return workspaceId ? getProfile(workspaceId) : null;
  }, [workspaceId]);
  const library = useRequest(readLibrary, { refreshKey: epoch });
  const workspace = useRequest(readWorkspace, {
    refreshKey: epoch * 2 + Number(visible),
    resetOnRequestChange: true,
  });
  const all = library.result?.ok ? library.result.data : undefined;
  const profiles = useMemo(
    () => selectProfiles(all ?? [], query, filter, sort, locale),
    [all, query, filter, sort, locale],
  );

  function open(request: ProfileDialogRequest) {
    setNotice(undefined);
    setDialog({ route, request });
  }

  function onAction(action: ProfileAction, profile: Profile) {
    open({ action, profile });
  }

  function onResult(
    request: ProfileDialogRequest,
    id: string,
    navigate: boolean,
  ) {
    refresh();
    if (!navigate || window.location.hash !== route) return;
    setDialog(undefined);
    if (request.action === "create" || request.action === "clone") {
      window.location.hash = profileRoute(id);
    } else if (request.action === "delete" && profileId === id) {
      window.location.hash = "#profiles";
    } else if (
      libraryActive &&
      (request.action === "delete" ||
        request.action === "archive" ||
        request.action === "restore")
    ) {
      document
        .getElementById("workspace-heading")
        ?.focus({ preventScroll: true });
    }
  }

  function onConflict(error: AppError, current: boolean) {
    if (current && window.location.hash === route) {
      setNotice(error);
      setDialog(undefined);
    }
    refresh();
  }

  return (
    <div className="profiles-page">
      {notice && (
        <div className="ui-surface profile-notice">
          <ErrorState error={notice} />
        </div>
      )}
      {!workspaceId ? (
        <>
          <div className="profile-library-toolbar ui-surface">
            <SearchInput
              aria-label={t("profiles.search")}
              placeholder={t("profiles.search")}
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
            <button
              type="button"
              className="profile-primary"
              onClick={() => open({ action: "create" })}
            >
              {t("profiles.action.create")}
            </button>
            <div className="profile-library-options">
              <label>
                {t("profiles.filter")}
                <select
                  value={filter}
                  onChange={(event) =>
                    setFilter(event.target.value as LibraryFilter)
                  }
                >
                  {filters.map((item) => (
                    <option value={item} key={item}>
                      {t(`profiles.filter.${item}`)}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                {t("profiles.sort")}
                <select
                  value={sort}
                  onChange={(event) =>
                    setSort(event.target.value as LibrarySort)
                  }
                >
                  {sorts.map((item) => (
                    <option value={item} key={item}>
                      {t(`profiles.field.${item}`)}
                    </option>
                  ))}
                </select>
              </label>
              <div
                className="profile-view"
                role="group"
                aria-label={t("profiles.view")}
              >
                {views.map((item) => (
                  <button
                    type="button"
                    aria-pressed={view === item}
                    key={item}
                    onClick={() => setView(item)}
                  >
                    {t(`profiles.view.${item}`)}
                  </button>
                ))}
              </div>
            </div>
          </div>
          {library.result === null ? (
            <LoadingState label={t("profiles.loading")} />
          ) : !library.result.ok ? (
            <div className="ui-surface profile-notice">
              <ErrorState error={library.result.error} />
              <button type="button" onClick={refresh}>
                {t("retry")}
              </button>
            </div>
          ) : profiles.length === 0 ? (
            <EmptyState>
              {t(all?.length ? "profiles.noResults" : "profiles.empty")}
            </EmptyState>
          ) : (
            <ul className="profile-library" data-view={view}>
              {profiles.map((profile) => (
                <li
                  className="profile-card ui-card"
                  key={profile.id}
                  data-selected={selected === profile.id}
                >
                  <ProfileCover profile={profile} />
                  <div className="profile-card-copy">
                    <h2 title={profile.name}>{profile.name}</h2>
                    <p
                      title={`Minecraft ${profile.game_version} · ${loaderNames[profile.loader]}`}
                    >
                      Minecraft {profile.game_version} ·{" "}
                      {loaderNames[profile.loader]}
                    </p>
                  </div>
                  <div className="profile-card-footer">
                    <ProfileStatus
                      profile={profile}
                      recovery={recovery.get(profile.id)}
                    />
                    <div className="profile-card-actions">
                      <a
                        className="profile-open"
                        href={profileRoute(profile.id)}
                        aria-label={`${t("profiles.open")} · ${profile.name}`}
                      >
                        {t("profiles.open")} <Icon name="arrow" />
                      </a>
                      <ProfileActions
                        compact
                        profile={profile}
                        recovery={recovery.get(profile.id)}
                        onAction={onAction}
                      />
                    </div>
                  </div>
                </li>
              ))}
            </ul>
          )}
        </>
      ) : (
        <>
          <a className="profile-back" href="#profiles">
            ← {t("profiles.back")}
          </a>
          {workspace.result === null ? (
            <LoadingState label={t("profiles.loading")} />
          ) : workspace.result.ok ? (
            <ProfileWorkspace
              key={workspaceId}
              visible={visible}
              profile={workspace.result.data}
              recovery={recovery.get(workspaceId)}
              onAction={onAction}
            />
          ) : (
            <div className="ui-surface profile-notice">
              <ErrorState error={workspace.result.error} />
              <button type="button" onClick={refresh}>
                {t("retry")}
              </button>
            </div>
          )}
        </>
      )}
      {activeDialog && (
        <ProfileDialog
          key={route}
          request={activeDialog}
          blocked={
            activeDialog.action === "create"
              ? undefined
              : blockedReason(
                  activeDialog.action,
                  activeDialog.profile,
                  recovery.get(activeDialog.profile.id),
                )
          }
          onDismiss={() => setDialog(undefined)}
          onResult={onResult}
          onConflict={onConflict}
        />
      )}
    </div>
  );
}
