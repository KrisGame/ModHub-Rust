import { usePreflightLabel } from "./preflight-progress";
import { memo, useEffect, useRef, useState } from "react";
import {
  controlActivity,
  type ActivityDownload,
  type ActivityInstall,
  type ActivitySnapshot,
  type DownloadAction,
} from "../shared/ipc/activity";
import { appErrorFromCode, type AppError } from "../shared/ipc/app-error";
import { useLocale, useTranslate } from "../shared/i18n/LocaleProvider";
import type { TranslationKey } from "../shared/i18n/messages";
import { installPhaseMessageKey } from "../shared/ipc/updates";
import { JobProgressBar } from "../shared/ui/JobProgressBar";
import { ContextPanel, Icon, SearchInput } from "../shared/ui/Spatial";
import { ErrorState, LoadingState } from "../shared/ui/RequestStatus";
import {
  activityGroups,
  activityModel,
  activityStore,
  downloadGroup,
  useActivity,
  type ActivityGroup,
} from "./activity-store";
import "./activity.css";

const pageSize = 24;
const kindLabels: Readonly<Record<string, TranslationKey | undefined>> = {
  mod: "local.kind.mod",
  resource_pack: "local.kind.resource_pack",
  shader_pack: "local.kind.shader_pack",
  data_pack: "local.kind.data_pack",
  world: "local.kind.world",
  modpack: "activity.kind.modpack",
  library: "activity.kind.library",
  asset: "activity.kind.asset",
  java: "activity.kind.java",
  icon: "activity.kind.icon",
};
const providerLabels: Readonly<Record<string, string | undefined>> = {
  modrinth: "Modrinth",
  curseforge: "CurseForge",
  mojang: "Mojang",
};
const progress = (percent: number | null) =>
  percent === null
    ? { kind: "indeterminate" as const }
    : { kind: "determinate" as const, percent };

function installGroup(row: ActivityInstall): ActivityGroup {
  if (row.state === "failed" || row.state === "needs_repair")
    return "attention";
  if (
    row.state === "completed" ||
    row.state === "rolled_back" ||
    row.state === "cancelled"
  )
    return "recent";
  return "active";
}

function ProfileLink({
  id,
  onNavigate,
}: {
  id: string;
  onNavigate?: () => void;
}) {
  const t = useTranslate();
  return (
    <a href={`#profiles/${id}`} onClick={onNavigate}>
      {t("activity.profile")} · {id.slice(0, 8)}
    </a>
  );
}

function ActivityActions({
  id,
  actions,
  onFocusRemoved,
}: {
  id: string;
  actions: (DownloadAction | "cancelInstall")[];
  onFocusRemoved?: () => void;
}) {
  const t = useTranslate();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<AppError>();
  const pending = useRef(false);
  async function run(action: DownloadAction | "cancelInstall") {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    setError(undefined);
    try {
      const result = await controlActivity(id, action);
      if (!result.ok) setError(result.error);
      else onFocusRemoved?.();
    } finally {
      activityStore.refresh();
      pending.current = false;
      setBusy(false);
    }
  }
  return (
    <>
      {actions.length > 0 && (
        <div className="activity-actions">
          {actions.map((action) => (
            <button
              type="button"
              key={action}
              aria-disabled={busy}
              onClick={() => void run(action)}
            >
              {t(`activity.action.${action}`)}
            </button>
          ))}
        </div>
      )}
      {error && <ErrorState error={error} />}
    </>
  );
}

const DownloadRow = memo(function DownloadRow({
  row,
  onSelect,
}: {
  row: ActivityDownload;
  onSelect: (id: string) => void;
}) {
  const t = useTranslate();
  const locale = useLocale();
  const opener = useRef<HTMLButtonElement>(null);
  const number = new Intl.NumberFormat(locale);
  const { bytes_downloaded, total_bytes, percent } = row.progress;
  const showProgress = ![
    "completed",
    "failed",
    "cancelled",
    "waiting_for_user",
  ].includes(row.state);
  return (
    <article className="activity-row ui-card">
      <header>
        <button
          ref={opener}
          type="button"
          onClick={() => onSelect(row.id)}
          title={row.filename}
        >
          {row.filename}
        </button>
        <span className="ui-badge">{t(`activity.download.${row.state}`)}</span>
      </header>
      <div className="activity-meter">
        {showProgress && (
          <JobProgressBar label={row.filename} progress={progress(percent)} />
        )}
        <div className="activity-metrics">
          <span>
            {number.format(bytes_downloaded)} /{" "}
            {total_bytes === null ? "—" : number.format(total_bytes)}{" "}
            {t("activity.bytes")}
          </span>
          <span>{percent === null ? "—" : number.format(percent) + "%"}</span>
          <span>
            {row.speed_bytes_per_sec === null
              ? "—"
              : `${number.format(row.speed_bytes_per_sec)} ${t("activity.speedUnit")}`}
          </span>
        </div>
      </div>
      {row.failure && (
        <p className="activity-error">
          {t(appErrorFromCode(row.failure.code).message_key)}
        </p>
      )}
      <ActivityActions
        id={row.id}
        actions={row.available_actions}
        onFocusRemoved={() => {
          if (
            opener.current?.closest("article")?.contains(document.activeElement)
          )
            opener.current.focus({ preventScroll: true });
        }}
      />
    </article>
  );
});

function InstallRow({
  row,
  waitingFor,
  onNavigate,
}: {
  row: ActivityInstall;
  waitingFor?: ActivityDownload;
  onNavigate?: () => void;
}) {
  const t = useTranslate();
  return (
    <article className="activity-row ui-card">
      <header>
        <strong>{t("activity.installation")}</strong>
        <span className="ui-badge">
          {t(
            row.state === "rolled_back"
              ? "activity.rolledBack"
              : installPhaseMessageKey(row.phase),
          )}
        </span>
      </header>
      <ProfileLink id={row.profile_id} onNavigate={onNavigate} />
      {installGroup(row) === "active" && (
        <JobProgressBar
          label={t("activity.installation")}
          progress={progress(row.percent)}
        />
      )}
      {row.state === "downloading" && waitingFor && (
        <p>
          {t(`activity.download.${waitingFor.state}`)} · {waitingFor.filename}
        </p>
      )}
      {row.failure && (
        <p className="activity-error">
          {t(appErrorFromCode(row.failure).message_key)}
        </p>
      )}
      <ActivityActions
        id={row.transaction_id}
        actions={row.cancellable ? ["cancelInstall"] : []}
      />
    </article>
  );
}

function DownloadDetails({
  row,
  snapshot,
  close,
  onNavigate,
}: {
  row: ActivityDownload;
  snapshot: ActivitySnapshot;
  close: () => void;
  onNavigate?: () => void;
}) {
  const t = useTranslate();
  const locale = useLocale();
  const title = useRef<HTMLHeadingElement>(null);
  useEffect(() => title.current?.focus({ preventScroll: true }), [row.id]);
  const txIds = new Set(
    snapshot.downloadLinks.filter(([, id]) => id === row.id).map(([id]) => id),
  );
  const installs = snapshot.installs.filter((install) =>
    txIds.has(install.transaction_id),
  );
  const tick = Date.parse(row.updated_at);
  return (
    <section className="activity-details ui-surface">
      <header>
        <h3 ref={title} tabIndex={-1}>
          {t("activity.details")}
        </h3>
        <button type="button" onClick={close}>
          {t("activity.close")}
        </button>
      </header>
      <strong>{row.filename}</strong>
      <p>
        {providerLabels[row.source] ??
          t(
            row.source === "local"
              ? "activity.source.local"
              : "activity.source.other",
          )}
        {" · "}
        {t(kindLabels[row.kind] ?? "activity.kind.other")}
        {Number.isFinite(tick) && ` · ${new Date(tick).toLocaleString(locale)}`}
      </p>
      <p>{t(`activity.download.${row.state}`)}</p>
      {installs.length > 0 && (
        <>
          <h4>{t("activity.consumers")}</h4>
          <ul>
            {installs.map((item) => (
              <li key={item.transaction_id}>
                <ProfileLink id={item.profile_id} onNavigate={onNavigate} /> ·{" "}
                {item.transaction_id.slice(0, 8)}
              </li>
            ))}
          </ul>
        </>
      )}
    </section>
  );
}

function CountSummary({
  entries,
  active,
}: {
  entries: Record<ActivityGroup, number>;
  active: number;
}) {
  const t = useTranslate();
  return (
    <dl className="activity-counts">
      {activityGroups.map((group) => (
        <div key={group}>
          <dt>{t(`activity.group.${group}`)}</dt>
          <dd>{group === "active" ? active : entries[group]}</dd>
        </div>
      ))}
    </dl>
  );
}

function downloadOrder(left: ActivityDownload, right: ActivityDownload) {
  if (
    downloadGroup(left) === downloadGroup(right) &&
    ["active", "waiting", "paused"].includes(downloadGroup(left))
  ) {
    return (
      left.created_at.localeCompare(right.created_at) ||
      left.id.localeCompare(right.id)
    );
  }
  return (
    right.updated_at.localeCompare(left.updated_at) ||
    left.id.localeCompare(right.id)
  );
}

function useSelectedDownload() {
  const [selected, setSelected] = useState<string>();
  const triggeredBy = useRef<HTMLElement | null>(null);
  const [select] = useState(() => (id: string) => {
    triggeredBy.current =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    setSelected(id);
  });
  return {
    selected,
    select,
    close: () => {
      setSelected(undefined);
      triggeredBy.current?.focus({ preventScroll: true });
    },
  };
}

function PreflightProgress() {
  const t = useTranslate();
  const stage = usePreflightLabel();
  return stage ? <div role="status">{t(stage)}</div> : null;
}
function PanelContents({
  snapshot,
  navigate,
}: {
  snapshot: ActivitySnapshot;
  navigate: () => void;
}) {
  const t = useTranslate();
  const { byGroup, activeJobs, recoveries } = activityModel(snapshot);
  const { selected, select, close } = useSelectedDownload();
  const downloads = [...(snapshot.downloads ?? [])].sort(downloadOrder);
  const chosen = downloads.find((row) => row.id === selected);
  const counts = { ...byGroup };
  for (const row of snapshot.installs) counts[installGroup(row)]++;
  for (const row of recoveries) {
    counts[
      row.status === "needs_repair"
        ? "attention"
        : row.status === "recovered"
          ? "recent"
          : "active"
    ]++;
  }
  const starting = snapshot.recovery?.checking_startup;
  const active =
    counts.active +
    activeJobs.length +
    (starting && recoveries.length === 0 ? 1 : 0);
  return (
    <>
      <PreflightProgress />
      <CountSummary entries={counts} active={active} />
      {starting && (
        <LoadingState label={t("install.recovery.checking_incomplete")} />
      )}
      {chosen && (
        <DownloadDetails
          row={chosen}
          snapshot={snapshot}
          close={close}
          onNavigate={navigate}
        />
      )}
      {snapshot.downloads === null && <p>{t("activity.unavailable")}</p>}
      {activityGroups.map((group) => {
        const physical = downloads.filter(
          (row) => downloadGroup(row) === group,
        );
        const installs = snapshot.installs.filter(
          (row) => installGroup(row) === group,
        );
        const recovery = recoveries.filter(
          (row) =>
            group ===
            (row.status === "needs_repair"
              ? "attention"
              : row.status === "recovered"
                ? "recent"
                : "active"),
        );
        const jobs = group === "active" ? activeJobs : [];
        if (
          physical.length + installs.length + recovery.length + jobs.length ===
          0
        )
          return null;
        return (
          <section className="activity-group" key={group}>
            <h3>{t(`activity.group.${group}`)}</h3>
            {installs.slice(0, 3).map((row) => {
              const ids = new Set(
                snapshot.downloadLinks
                  .filter(([id]) => id === row.transaction_id)
                  .map(([, id]) => id),
              );
              const waitingFor = downloads.find(
                (item) =>
                  ids.has(item.id) &&
                  ["waiting", "paused", "attention"].includes(
                    downloadGroup(item),
                  ),
              );
              return (
                <InstallRow
                  key={row.transaction_id}
                  row={row}
                  waitingFor={waitingFor}
                  onNavigate={navigate}
                />
              );
            })}
            {recovery.slice(0, 3).map((row) => (
              <article className="activity-row ui-card" key={row.profileId}>
                <header>
                  <strong>{t("activity.recovery")}</strong>
                  <span className="ui-badge">{t(row.statusKey)}</span>
                </header>
                <ProfileLink id={row.profileId} onNavigate={navigate} />
                {group === "active" && (
                  <JobProgressBar
                    label={t(row.statusKey)}
                    progress={progress(row.percent)}
                  />
                )}
              </article>
            ))}
            {physical.slice(0, 3).map((row) => (
              <DownloadRow key={row.id} row={row} onSelect={select} />
            ))}
            {jobs.map((job) => (
              <article className="activity-row ui-card" key={job.id}>
                <strong>
                  {t(
                    job.state.status === "cancelling"
                      ? "activity.jobCancelling"
                      : "activity.job",
                  )}
                </strong>
                <JobProgressBar
                  label={t("activity.job")}
                  progress={job.progress}
                />
              </article>
            ))}
          </section>
        );
      })}
      {counts.waiting +
        counts.paused +
        counts.attention +
        counts.recent +
        active ===
        0 &&
        snapshot.downloads !== null && (
          <p className="request-state">{t("activity.empty")}</p>
        )}
    </>
  );
}

function SnapshotStatus({ error }: { error: AppError | undefined }) {
  const t = useTranslate();
  return error ? (
    <>
      <ErrorState error={error} />
      <button type="button" onClick={() => activityStore.refresh()}>
        {t("retry")}
      </button>
    </>
  ) : (
    <LoadingState label={t("activity.loading")} />
  );
}

export function GlobalActivity() {
  const t = useTranslate();
  const { snapshot, error, notice } = useActivity();
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const previousFocus = useRef<HTMLElement | null>(null);
  useEffect(() => {
    if (open) heading.current?.focus({ preventScroll: true });
  }, [open]);
  function close() {
    setOpen(false);
    const target = previousFocus.current;
    (target?.isConnected ? target : trigger.current)?.focus({
      preventScroll: true,
    });
    previousFocus.current = null;
  }
  function navigate() {
    previousFocus.current = null;
    setOpen(false);
  }
  const model = snapshot ? activityModel(snapshot) : null;
  const active = model
    ? model.byGroup.active +
      model.activeJobs.length +
      (snapshot?.installs.filter((row) => installGroup(row) === "active")
        .length ?? 0) +
      model.recoveries.filter(
        (item) => item.status !== "needs_repair" && item.status !== "recovered",
      ).length
    : 0;
  return (
    <div
      className="activity-dock"
      onKeyDown={(event) => {
        if (event.key === "Escape" && open) {
          event.stopPropagation();
          close();
        }
      }}
    >
      {open && (
        <ContextPanel
          className="activity-popover"
          id="activity-popover"
          aria-labelledby="activity-heading"
        >
          <header className="activity-panel-header">
            <h2 id="activity-heading" ref={heading} tabIndex={-1}>
              {t("activity")}
            </h2>
            <button type="button" onClick={close}>
              {t("activity.close")}
            </button>
          </header>
          <a
            className="activity-workspace-link"
            href="#downloads"
            onClick={navigate}
          >
            {t("downloads")} <Icon name="arrow" />
          </a>
          {snapshot ? (
            <PanelContents snapshot={snapshot} navigate={navigate} />
          ) : (
            <SnapshotStatus error={error} />
          )}
        </ContextPanel>
      )}
      {notice && !open && (
        <div className="activity-notice ui-surface">
          <span role="status">
            {t(notice.message)}
            {notice.count > 1 && ` · +${notice.count - 1}`}
          </span>
          <button
            type="button"
            onClick={activityStore.dismiss}
            aria-label={t("activity.close")}
          >
            ×
          </button>
        </div>
      )}
      <button
        ref={trigger}
        className="activity-trigger ui-glass"
        type="button"
        aria-expanded={open}
        aria-controls={open ? "activity-popover" : undefined}
        onPointerDown={() => {
          if (
            !open &&
            document.activeElement instanceof HTMLElement &&
            document.activeElement !== document.body
          )
            previousFocus.current = document.activeElement;
        }}
        onClick={() => {
          if (open) close();
          else {
            activityStore.refresh();
            setOpen(true);
          }
        }}
      >
        <Icon name="downloads" />
        {t("activity")}
        {active > 0 && <span className="ui-badge">{active}</span>}
      </button>
    </div>
  );
}

export function DownloadsPage() {
  const t = useTranslate();
  const locale = useLocale();
  const { snapshot, error } = useActivity();
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<"all" | ActivityGroup>("all");
  const [page, setPage] = useState(0);
  const { selected, select, close } = useSelectedDownload();
  if (!snapshot) return <SnapshotStatus error={error} />;
  if (!snapshot.downloads)
    return <p className="request-state">{t("activity.unavailable")}</p>;
  const { byGroup } = activityModel(snapshot);
  const known = new Map(
    snapshot.installs.map((install) => [install.transaction_id, install]),
  );
  const targets = new Map<string, string>();
  for (const [tx, dl] of snapshot.downloadLinks)
    targets.set(
      dl,
      `${targets.get(dl) ?? ""} ${tx} ${known.get(tx)?.profile_id ?? ""}`,
    );
  const keyword = query.trim().toLocaleLowerCase(locale);
  const filtered = snapshot.downloads
    .filter(
      (row) =>
        (filter === "all" || downloadGroup(row) === filter) &&
        `${row.filename} ${row.kind} ${row.source} ${targets.get(row.id) ?? ""}`
          .toLocaleLowerCase(locale)
          .includes(keyword),
    )
    .sort(
      (left, right) =>
        activityGroups.indexOf(downloadGroup(left)) -
          activityGroups.indexOf(downloadGroup(right)) ||
        downloadOrder(left, right),
    );
  const pages = Math.ceil(filtered.length / pageSize);
  const currentPage = Math.min(page, Math.max(0, pages - 1));
  const chosen = snapshot.downloads.find((row) => row.id === selected);
  return (
    <div className="downloads-workspace">
      <PreflightProgress />
      <CountSummary entries={byGroup} active={byGroup.active} />
      <div className="activity-toolbar ui-surface">
        <SearchInput
          aria-label={t("activity.search")}
          placeholder={t("activity.search")}
          value={query}
          onChange={(event) => {
            setQuery(event.target.value);
            setPage(0);
          }}
        />
        <select
          aria-label={t("activity.filter")}
          value={filter}
          onChange={(event) => {
            const value = activityGroups.find(
              (group) => group === event.target.value,
            );
            setFilter(value ?? "all");
            setPage(0);
          }}
        >
          <option value="all">{t("activity.all")}</option>
          {activityGroups.map((group) => (
            <option value={group} key={group}>
              {t(`activity.group.${group}`)}
            </option>
          ))}
        </select>
      </div>
      <div className="downloads-layout">
        <section className="activity-group" aria-label={t("downloads")}>
          {filtered
            .slice(currentPage * pageSize, (currentPage + 1) * pageSize)
            .map((row) => (
              <DownloadRow key={row.id} row={row} onSelect={select} />
            ))}
          {filtered.length === 0 && (
            <p className="request-state">{t("activity.empty")}</p>
          )}
          {pages > 1 && (
            <nav className="activity-actions" aria-label={t("activity.pages")}>
              <button
                type="button"
                disabled={currentPage === 0}
                onClick={() => setPage(currentPage - 1)}
              >
                {t("activity.previous")}
              </button>
              <span>
                {currentPage + 1} / {pages}
              </span>
              <button
                type="button"
                disabled={currentPage + 1 === pages}
                onClick={() => setPage(currentPage + 1)}
              >
                {t("activity.next")}
              </button>
            </nav>
          )}
        </section>
        {chosen && (
          <DownloadDetails row={chosen} snapshot={snapshot} close={close} />
        )}
      </div>
    </div>
  );
}
