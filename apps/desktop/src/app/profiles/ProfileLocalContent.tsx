import { useLayoutEffect, useMemo, useRef, useState } from "react";
import type { FormEvent } from "react";
import { useLocale, useTranslate } from "../../shared/i18n/LocaleProvider";
import type { TranslationKey } from "../../shared/i18n/messages";
import { normalizeIpcError } from "../../shared/ipc/app-error";
import type { AppError } from "../../shared/ipc/app-error";
import type { ProfileCardRecoveryState } from "../../shared/ipc/install";
import {
  identifyLocalContent,
  importLocalContent,
  previewContentActivity,
  setContentActivity,
} from "../../shared/ipc/local-content";
import type {
  ActivityPreview,
  ActivityRequest,
  LocalIdentification,
  LocalImportResult,
} from "../../shared/ipc/local-content";
import type { ProfileInstalledEntryDto } from "../../shared/ipc/preview";
import type { Profile } from "../../shared/ipc/profiles";
import { ErrorState, LoadingState } from "../../shared/ui/RequestStatus";
import { Dialog, EmptyState, SearchInput } from "../../shared/ui/Spatial";
import type { Anchor } from "../catalog-layout";
import { LocalContentInspector, localSource } from "./LocalContentInspector";
import { LocalContentRows } from "./LocalContentRows";
import type { LocalRow } from "./LocalContentRows";
import {
  activities,
  categories,
  defaultLocalView,
  localTitle,
  origins,
  selectLocalFiles,
  selectLocalWorlds,
  sorts,
  statuses,
} from "./local-content-view";
import type { Category, LocalView } from "./local-content-view";
import { useLocalContent } from "./useLocalContent";
import "./local-content.css";

const emptyEntries: ProfileInstalledEntryDto[] = [];
const preferences = new Map<
  string,
  { view: LocalView; anchors: Map<string, Anchor> }
>();
const outstandingMutations = new Set<string>();

function saveView(
  profileId: string,
  view: LocalView,
  anchors: Map<string, Anchor>,
) {
  preferences.delete(profileId);
  preferences.set(profileId, { view, anchors });
  if (preferences.size > 64) {
    const oldest = preferences.keys().next().value;
    if (oldest) preferences.delete(oldest);
  }
}

interface Confirmation {
  request: ActivityRequest;
  preview: ActivityPreview;
  generation: number;
  title: string;
}

export function ProfileLocalContent({
  profile,
  recovery,
  active,
  onBusy,
}: {
  profile: Profile;
  recovery?: ProfileCardRecoveryState;
  active: boolean;
  onBusy: (busy: boolean) => void;
}) {
  const t = useTranslate();
  const locale = useLocale();
  const { id } = profile;
  const [view, setView] = useState(
    () => preferences.get(id)?.view ?? defaultLocalView,
  );
  const [anchors] = useState(
    () => preferences.get(id)?.anchors ?? new Map<string, Anchor>(),
  );
  const content = useLocalContent(
    id,
    active,
    `${profile.revision}:${profile.state}:${recovery?.status ?? ""}`,
  );
  const [busy, setBusy] = useState<
    "import" | "lookup" | "preview" | "activity"
  >();
  const [error, setError] = useState<AppError>();
  const [notice, setNotice] = useState<TranslationKey>();
  const [imported, setImported] = useState<LocalImportResult>();
  const [lookup, setLookup] = useState<{
    key: string;
    sha: string | null;
    results: LocalIdentification[];
  }>();
  const [importOpen, setImportOpen] = useState(false);
  const [importFile, setImportFile] = useState<File>();
  const [importWorld, setImportWorld] = useState("");
  const [confirmation, setConfirmation] = useState<Confirmation>();
  const dialog = useRef<HTMLDialogElement>(null);
  const listSection = useRef<HTMLElement>(null);
  const rowTrigger = useRef<HTMLElement>(undefined);
  const revealInspector = useRef(false);
  const scope = useRef(0);
  const selectionScope = useRef(0);
  const processing = useRef(false);

  useLayoutEffect(() => {
    if (!active) {
      setImportOpen(false);
      setImportFile(undefined);
      setConfirmation(undefined);
    }
    return () => {
      scope.current += 1;
    };
  }, [active]);

  useLayoutEffect(() => {
    selectionScope.current += 1;
  }, [view.category, view.selected, view.world]);

  const dialogOpen = active && (importOpen || !!confirmation);
  useLayoutEffect(() => {
    const node = dialog.current;
    if (dialogOpen && !node?.open) node?.showModal();
    if (!dialogOpen && node?.open) node.close();
    return () => {
      if (node?.open) node.close();
    };
  }, [dialogOpen]);

  const { snapshot, worlds } = content;
  const entries = snapshot?.entries ?? emptyEntries;
  const visibleFiles = useMemo(
    () => selectLocalFiles(entries, view, locale),
    [entries, view, locale],
  );
  const rows = useMemo<LocalRow[]>(
    () =>
      view.category === "world"
        ? selectLocalWorlds(worlds?.worlds ?? [], view, locale).map(
            (world) => ({
              key: world.name,
              title: world.name,
              status: `local.world.${world.status}`,
            }),
          )
        : visibleFiles.map((entry) => ({
            key: entry.key,
            title: localTitle(entry),
            subtitle: entry.version_number
              ? `${entry.filename} · ${entry.version_number}`
              : entry.filename,
            status: `local.status.${entry.status}`,
            source: localSource(entry),
          })),
    [view, worlds, locale, visibleFiles],
  );

  const entry = visibleFiles.find((item) => item.key === view.selected);
  const world =
    view.category === "world"
      ? worlds?.worlds.find((item) => item.name === view.selected)
      : undefined;
  const selectedWorld = worlds?.worlds.find((item) => item.name === view.world);
  const validWorlds =
    worlds?.worlds.filter((item) => item.status === "valid") ?? [];
  const filesCurrent =
    !!snapshot?.complete &&
    !snapshot.stale &&
    !snapshot.truncated &&
    !content.loading &&
    !content.snapshotError;
  const blocked =
    recovery?.lockReasonKey ??
    (profile.state === "needs_repair"
      ? "profiles.repairHint"
      : profile.state !== "draft" && profile.state !== "ready"
        ? "local.block.profile_locked"
        : !filesCurrent
          ? "local.block.stale_snapshot"
          : undefined);
  const activityBlocked =
    blocked ??
    (entry &&
    (entry.content_kind !== "mod" ||
      !entry.present_on_disk ||
      !entry.in_lockfile)
      ? "local.block.protected_file"
      : undefined);
  const mutationBusy = busy !== undefined || outstandingMutations.has(id);
  const noticeInside = importOpen || confirmation !== undefined;
  const confirmationCurrent =
    confirmation !== undefined &&
    confirmation.generation === content.checkedGeneration &&
    confirmation.preview.profile_revision === snapshot?.profile_revision &&
    confirmation.preview.snapshot_fingerprint === snapshot?.state_fingerprint;

  function patchView(patch: Partial<LocalView>) {
    const next = { ...view, ...patch };
    setView(next);
    saveView(id, next, anchors);
  }

  function chooseCategory(category: Category) {
    patchView({
      category,
      selected: "",
      ...(view.category === "world" ? { sort: "name" } : {}),
    });
    setError(undefined);
    setNotice(undefined);
  }

  function closeInspector() {
    patchView({ selected: "" });
    const trigger = rowTrigger.current;
    const destination = trigger?.isConnected ? trigger : listSection.current;
    destination?.focus({ preventScroll: true });
    destination?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }

  async function run(
    action: NonNullable<typeof busy>,
    work: (current: () => boolean) => Promise<void>,
  ) {
    if (processing.current || outstandingMutations.has(id) || !active) return;
    const mutation = action === "activity" || action === "import";
    const started = scope.current;
    const selection = selectionScope.current;
    const current = () =>
      scope.current === started &&
      (mutation || selectionScope.current === selection);
    processing.current = true;
    if (mutation) {
      outstandingMutations.add(id);
      onBusy(true);
    }
    setBusy(action);
    setNotice(undefined);
    setError(undefined);
    try {
      await work(current);
    } catch (reason) {
      if (current()) setError(normalizeIpcError(reason));
    } finally {
      processing.current = false;
      if (mutation) {
        outstandingMutations.delete(id);
        onBusy(false);
        content.refresh();
      }
      setBusy(undefined);
    }
  }

  function reviewActivity() {
    if (!entry || activityBlocked) return;
    const request = {
      profile_id: id,
      entry_key: entry.key,
      enabled: !entry.enabled,
    };
    const generation = content.generation.current;
    void run("preview", async (current) => {
      const result = await previewContentActivity(request);
      if (!current()) return;
      if (!result.ok) {
        setError(result.error);
        content.refresh();
      } else if (generation !== content.generation.current) {
        setNotice("local.block.stale_snapshot");
      } else {
        setConfirmation({
          request,
          generation,
          preview: result.data,
          title: localTitle(entry),
        });
      }
    });
  }

  function applyActivity() {
    if (
      !confirmation ||
      confirmation.preview.blocked_reason ||
      blocked ||
      !confirmationCurrent ||
      confirmation.generation !== content.generation.current
    )
      return;
    void run("activity", async (current) => {
      const result = await setContentActivity(
        confirmation.request,
        confirmation.preview,
      );
      if (!current()) return;
      setConfirmation(undefined);
      if (result.ok) setNotice("local.activitySaved");
      else setError(result.error);
    });
  }

  function findSource() {
    if (!entry?.present_on_disk || !filesCurrent) return;
    const generation = content.generation.current;
    void run("lookup", async (current) => {
      setLookup(undefined);
      const result = await identifyLocalContent(id, entry.key);
      if (!current()) return;
      if (generation !== content.generation.current)
        setNotice("local.block.stale_snapshot");
      else if (result.ok)
        setLookup({
          key: entry.key,
          sha: entry.actual_sha256,
          results: result.data,
        });
      else setError(result.error);
    });
  }

  function closeDialog() {
    if (busy === "import" || busy === "activity") return;
    setImportOpen(false);
    setImportFile(undefined);
    setConfirmation(undefined);
    setError(undefined);
  }

  function submitImport(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (
      !importFile ||
      !snapshot ||
      blocked ||
      content.checkedGeneration !== content.generation.current ||
      (view.category === "data_pack" &&
        (content.worldsError ||
          !validWorlds.some((item) => item.name === importWorld)))
    )
      return;
    const targetWorld = view.category === "data_pack" ? importWorld : undefined;
    void run("import", async (current) => {
      const result = await importLocalContent(
        id,
        snapshot.profile_revision,
        importFile,
        targetWorld,
      );
      if (!current()) return;
      if (!result.ok) {
        setError(result.error);
      } else {
        setImported(result.data);
        setImportOpen(false);
        setImportFile(undefined);
        patchView({
          category: result.data.content_kind,
          world: targetWorld ?? view.world,
          selected: "",
        });
      }
    });
  }

  function chooseImport() {
    setError(undefined);
    setImported(undefined);
    setNotice(undefined);
    setImportWorld(selectedWorld?.status === "valid" ? selectedWorld.name : "");
    setImportOpen(true);
  }

  const importedEntry =
    imported &&
    entries.find(
      (item) =>
        item.relative_path === imported.relative_path && item.present_on_disk,
    );
  const compatibility =
    entry &&
    importedEntry?.key === entry.key &&
    imported?.transaction.target_revision === snapshot?.profile_revision
      ? imported?.compatibility
      : undefined;
  const inspector = entry || world;
  useLayoutEffect(() => {
    if (!inspector || !revealInspector.current) return;
    revealInspector.current = false;
    const title = document.getElementById("local-inspector-title");
    title?.focus({ preventScroll: true });
    const panel = title?.closest(".local-inspector");
    const list = listSection.current;
    if (
      panel &&
      list &&
      panel.getBoundingClientRect().top >= list.getBoundingClientRect().bottom
    ) {
      panel.scrollIntoView({ block: "start", inline: "nearest" });
    }
  });
  const results =
    entry && lookup?.key === entry.key && lookup.sha === entry.actual_sha256
      ? lookup.results
      : undefined;

  function worldOptions() {
    return (
      <>
        <option value="">{t("local.chooseWorld")}</option>
        {view.world &&
          !worlds?.unavailable &&
          !worlds?.truncated &&
          !worlds?.worlds.some((item) => item.name === view.world) && (
            <option value={view.world} disabled>
              {view.world} · {t("local.world.missing")}
            </option>
          )}
        {worlds?.worlds.map((item) => (
          <option
            key={item.name}
            value={item.name}
            disabled={item.status !== "valid"}
          >
            {item.name}
            {item.status !== "valid" && ` · ${t(`local.world.${item.status}`)}`}
          </option>
        ))}
      </>
    );
  }

  return (
    <div className="local-workspace">
      <header className="local-heading">
        <h3>{t("catalogLocal")}</h3>
        <div className="local-actions">
          <button
            type="button"
            onClick={content.refresh}
            disabled={content.loading || mutationBusy}
          >
            {t("local.refresh")}
          </button>
          {view.category !== "world" && (
            <button
              type="button"
              onClick={chooseImport}
              disabled={
                !!blocked ||
                mutationBusy ||
                (view.category === "data_pack" &&
                  (!validWorlds.length || !!content.worldsError))
              }
            >
              {t("local.import")}
            </button>
          )}
        </div>
      </header>
      <div
        className="local-categories"
        role="group"
        aria-label={t("local.kind")}
      >
        {categories.map((category) => (
          <button
            key={category}
            type="button"
            aria-pressed={view.category === category}
            onClick={() => chooseCategory(category)}
          >
            {t(`local.kind.${category}`)}
          </button>
        ))}
      </div>
      <div className="local-grid" data-inspector={Boolean(inspector)}>
        <section
          className="local-main"
          ref={listSection}
          tabIndex={-1}
          aria-label={t("local.results")}
        >
          <div className="local-controls">
            <SearchInput
              aria-label={t("local.search")}
              placeholder={t("local.search")}
              value={view.query}
              onChange={(event) => patchView({ query: event.target.value })}
            />
            <label>
              {t("local.sort")}
              <select
                value={
                  view.sort === "size" && view.category === "world"
                    ? "name"
                    : view.sort
                }
                onChange={(event) =>
                  patchView({ sort: event.target.value as LocalView["sort"] })
                }
              >
                {sorts
                  .filter(
                    (value) => value !== "size" || view.category !== "world",
                  )
                  .map((value) => (
                    <option key={value} value={value}>
                      {t(`local.sort.${value}`)}
                    </option>
                  ))}
              </select>
            </label>
            <label>
              {t("local.view")}
              <select
                value={view.mode}
                onChange={(event) =>
                  patchView({ mode: event.target.value as LocalView["mode"] })
                }
              >
                <option value="list">{t("local.list")}</option>
                <option value="table">{t("local.table")}</option>
              </select>
            </label>
          </div>
          {view.category !== "world" && (
            <div className="local-controls local-filters">
              {view.category === "data_pack" && (
                <label>
                  {t("local.world")}
                  <select
                    value={view.world}
                    onChange={(event) =>
                      patchView({ world: event.target.value, selected: "" })
                    }
                  >
                    {worldOptions()}
                  </select>
                </label>
              )}
              <label>
                {t("local.activity")}
                <select
                  value={view.activity}
                  onChange={(event) =>
                    patchView({
                      activity: event.target.value as LocalView["activity"],
                    })
                  }
                >
                  {activities.map((value) => (
                    <option key={value} value={value}>
                      {t(`local.${value}`)}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                {t("local.origin")}
                <select
                  value={view.origin}
                  onChange={(event) =>
                    patchView({
                      origin: event.target.value as LocalView["origin"],
                    })
                  }
                >
                  {origins.map((value) => (
                    <option key={value} value={value}>
                      {t(`local.origin.${value}`)}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                {t("local.status")}
                <select
                  value={view.status}
                  onChange={(event) =>
                    patchView({
                      status: event.target.value as LocalView["status"],
                    })
                  }
                >
                  {statuses.map((value) => (
                    <option key={value} value={value}>
                      {t(`local.status.${value}`)}
                    </option>
                  ))}
                </select>
              </label>
            </div>
          )}

          <div className="local-feedback">
            {content.loading && !snapshot ? (
              <LoadingState label={t("local.loading")} />
            ) : null}
            {content.snapshotError && (
              <ErrorState
                error={content.snapshotError}
                onRetry={content.refresh}
              />
            )}
            {(view.category === "world" || view.category === "data_pack") &&
              content.worldsError && (
                <ErrorState
                  error={content.worldsError}
                  onRetry={content.refresh}
                />
              )}
            {content.watcherUnavailable && (
              <p role="status">{t("local.watcherUnavailable")}</p>
            )}
            {worlds?.unavailable &&
              (view.category === "world" || view.category === "data_pack") && (
                <p role="status">{t("local.worldsUnavailable")}</p>
              )}
            {(snapshot?.truncated || worlds?.truncated) && (
              <p role="status">{t("local.truncated")}</p>
            )}
            {snapshot?.warnings.length ? (
              <details>
                <summary>
                  {t("local.scanWarnings")} ({snapshot.warnings.length})
                </summary>
                <ul>
                  {[
                    ...new Set(
                      snapshot.warnings.map((warning) => warning.code),
                    ),
                  ].map((code) => (
                    <li key={code}>{t(`local.warning.${code}`)}</li>
                  ))}
                </ul>
              </details>
            ) : null}
            {blocked && view.category !== "world" && !content.loading && (
              <p>{t(blocked)}</p>
            )}
            {busy && <p role="status">{t(`local.busy.${busy}`)}</p>}
            {error && !noticeInside && <ErrorState error={error} />}
            {notice && <p role="status">{t(notice)}</p>}
            {imported && (
              <div className="local-import-result" role="status">
                <strong>
                  {t("local.imported")} · {imported.title}
                </strong>
                <span>
                  {t(`local.kind.${imported.content_kind}`)} ·{" "}
                  {t(`local.compatibility.${imported.compatibility}`)}
                </span>
                <span>{imported.relative_path}</span>
                {importedEntry?.actual_sha256 && (
                  <code>SHA-256 {importedEntry.actual_sha256}</code>
                )}
              </div>
            )}
          </div>

          {rows.length ? (
            <>
              <p className="local-count">
                {t("local.count")}{" "}
                <output>{rows.length.toLocaleString(locale)}</output>
              </p>
              <LocalContentRows
                rows={rows}
                selected={view.selected}
                onSelect={(key) => {
                  if (document.activeElement instanceof HTMLElement)
                    rowTrigger.current = document.activeElement;
                  revealInspector.current = true;
                  patchView({ selected: key });
                }}
                scope={`${view.category}:${view.category === "data_pack" ? view.world : ""}`}
                anchors={anchors}
                table={view.mode === "table"}
                active={active}
              />
            </>
          ) : (
            !content.loading &&
            (view.category === "world" ? worlds : snapshot) && (
              <EmptyState>
                {t(
                  view.category === "data_pack" && !view.world
                    ? "local.chooseWorld"
                    : "local.empty",
                )}
              </EmptyState>
            )
          )}
        </section>

        {inspector && (
          <LocalContentInspector
            entry={entry}
            world={world}
            onClose={closeInspector}
            compatibility={compatibility}
            results={results}
          >
            {entry && (
              <>
                <div className="local-actions">
                  <button
                    type="button"
                    onClick={findSource}
                    disabled={
                      mutationBusy || !filesCurrent || !entry.present_on_disk
                    }
                  >
                    {t("local.lookup")}
                  </button>
                  <button
                    type="button"
                    onClick={reviewActivity}
                    disabled={mutationBusy || !!activityBlocked}
                  >
                    {t(entry.enabled ? "local.disable" : "local.enable")}
                  </button>
                </div>
                {activityBlocked && (
                  <p className="profile-hint">{t(activityBlocked)}</p>
                )}
                <p className="profile-hint">{t("local.dependenciesHint")}</p>
              </>
            )}
            {world?.status === "valid" && (
              <button
                type="button"
                onClick={() =>
                  patchView({
                    category: "data_pack",
                    world: world.name,
                    selected: "",
                    query: "",
                  })
                }
              >
                {t("local.kind.data_pack")}
              </button>
            )}
          </LocalContentInspector>
        )}
      </div>

      <Dialog
        ref={dialog}
        title={t(importOpen ? "local.import" : "local.activity")}
        onCancel={(event) => {
          event.preventDefault();
          closeDialog();
        }}
      >
        {importOpen && (
          <form className="local-dialog-form" onSubmit={submitImport}>
            <label>
              {t("local.filename")}
              <input
                type="file"
                accept={view.category === "mod" ? ".jar" : ".zip"}
                disabled={busy === "import"}
                required
                onChange={(event) => {
                  setImportFile(event.target.files?.[0]);
                  setError(undefined);
                }}
              />
            </label>
            {view.category === "data_pack" && (
              <label>
                {t("local.world")}
                <select
                  required
                  disabled={busy === "import"}
                  value={importWorld}
                  onChange={(event) => setImportWorld(event.target.value)}
                >
                  {worldOptions()}
                </select>
              </label>
            )}
            <p>{t("local.importHint")}</p>
            {busy === "import" && (
              <LoadingState label={t("local.busy.import")} />
            )}
            {error && <ErrorState error={error} />}
            {error?.code === "INVALID_REQUEST" && (
              <p>{t("local.import.invalid")}</p>
            )}
            {error?.code === "INSTALL_CONFLICT" && (
              <p>{t("local.import.conflict")}</p>
            )}
            {blocked && !content.loading && <p>{t(blocked)}</p>}
            <div className="local-actions">
              <button
                type="button"
                onClick={closeDialog}
                disabled={busy === "import"}
              >
                {t("local.cancel")}
              </button>
              <button
                type="submit"
                disabled={
                  !importFile ||
                  mutationBusy ||
                  !!blocked ||
                  (view.category === "data_pack" &&
                    (!validWorlds.some((item) => item.name === importWorld) ||
                      !!content.worldsError))
                }
              >
                {t("local.import")}
              </button>
            </div>
          </form>
        )}
        {confirmation && (
          <div className="local-dialog-form">
            <p>
              <strong>{confirmation.title}</strong> ·{" "}
              {t(
                confirmation.request.enabled ? "local.enable" : "local.disable",
              )}
            </p>
            {!confirmation.request.enabled && (
              <p>
                {t("local.dependencies")} ·{" "}
                {t(`local.coverage.${confirmation.preview.coverage}`)}
              </p>
            )}
            {confirmation.preview.affected_entries.length > 0 && (
              <ul>
                {confirmation.preview.affected_entries.map((key) => {
                  const affected = entries.find((item) => item.key === key);
                  return (
                    <li key={key}>{affected ? localTitle(affected) : key}</li>
                  );
                })}
              </ul>
            )}
            {confirmation.preview.blocked_reason && (
              <p role="status">
                {t(`local.block.${confirmation.preview.blocked_reason}`)}
              </p>
            )}
            {!confirmationCurrent && !confirmation.preview.blocked_reason && (
              <p role="status">{t("local.block.stale_snapshot")}</p>
            )}
            {busy === "activity" && (
              <LoadingState label={t("local.busy.activity")} />
            )}
            <div className="local-actions">
              <button
                type="button"
                onClick={closeDialog}
                disabled={busy === "activity"}
              >
                {t("local.cancel")}
              </button>
              {!confirmation.preview.blocked_reason && (
                <button
                  type="button"
                  onClick={applyActivity}
                  disabled={!!blocked || mutationBusy || !confirmationCurrent}
                >
                  {t("local.confirm")}
                </button>
              )}
            </div>
          </div>
        )}
      </Dialog>
    </div>
  );
}
