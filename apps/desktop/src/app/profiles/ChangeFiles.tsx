import { useMemo, useRef, useState } from "react";
import { useLocale, useTranslate } from "../../shared/i18n/LocaleProvider";
import type { TranslationKey } from "../../shared/i18n/messages";
import { sourceIdKey } from "../../shared/ipc/catalog";
import { formatKnownBytes } from "../../shared/ipc/preview";
import {
  migrationStatusMessageKey,
  updateStatusMessageKey,
  type MigrationItemAssessment,
  type UpdateCheckEntry,
  type VersionDiffView,
  type MigrationDecisionKind,
  type MigrationReasonCode,
} from "../../shared/ipc/updates";
import { ErrorState, LoadingState } from "../../shared/ui/RequestStatus";
import { SearchInput, EmptyState } from "../../shared/ui/Spatial";
import { sourceName } from "../CatalogFilters";
import { ProjectLink } from "../ProjectDescription";
import { VersionSupplement } from "../ProjectVersions";
import { useProjectSource, useProjectVersions } from "../project-view";
import {
  setMigrationEntryDecision,
  toggleUpdateSelection,
  toUpdateBlockReasonView,
} from "../profile-updates";
import type { Changes } from "./useProfileChanges";

const reasons: Record<MigrationReasonCode, TranslationKey> = {
  already_compatible: "previewStatusFullyResolved",
  target_upgrade_available: "migration.status.upgrade",
  target_version_replacement: "migration.status.replace",
  target_downgrade_required: "migration.status.downgrade",
  verified_cross_source_alternative:
    "migration.status.replace_with_alternative",
  no_compatible_version_for_target: "changes.noCompatible",
  cross_loader_not_guaranteed: "changes.manual",
  vanilla_target_disallows_mod_loader: "changes.vanilla",
  indeterminate_version_order: "updates.block.indeterminate_version_order",
  manual_download_required: "updates.block.manual_download_required",
  metadata_unavailable: "updates.block.metadata_unavailable",
  protected_file_requires_confirmation: "changes.protected",
  unknown_origin_needs_review: "changes.unknown",
  disabled_by_user: "migration.status.disabled",
  removed_by_user: "migration.status.removed",
  disabled_preserved: "migration.status.disabled_preserved",
  missing_from_disk: "migration.status.missing",
  dependency_conflict: "updates.block.dependency_conflict",
  reverse_dependency_conflict: "updates.block.reverse_dependency_conflict",
};
type Entry = MigrationItemAssessment | UpdateCheckEntry;
function status(e: Entry) {
  return "candidate" in e
    ? updateStatusMessageKey(e.status)
    : migrationStatusMessageKey(e.status);
}
function proposed(e: Entry) {
  return "candidate" in e
    ? (e.candidate?.candidate_version ?? e.candidate?.candidate_filename)
    : (e.target_version_number ?? e.target_filename);
}
export function filterChanges(
  entries: Entry[],
  query: string,
  filter: string,
  sort: string,
  locale: string,
) {
  const key = query.trim().toLocaleLowerCase(locale);
  const compare = new Intl.Collator(locale, {
    numeric: true,
    sensitivity: "base",
  }).compare;
  return entries
    .filter(
      (e) =>
        (!filter || filter === e.status) &&
        (!key ||
          [
            e.title,
            e.filename,
            e.current_version_number,
            proposed(e),
            "candidate" in e
              ? e.candidate?.candidate_filename
              : e.target_filename,
          ]
            .join(" ")
            .toLocaleLowerCase(locale)
            .includes(key)),
    )
    .sort(
      (a, b) =>
        (sort === "status" ? compare(a.status, b.status) : 0) ||
        compare(a.title, b.title),
    );
}
export function ChangeFiles({ c, entries }: { c: Changes; entries: Entry[] }) {
  const t = useTranslate(),
    locale = useLocale();
  const [query, search] = useState(""),
    [filter, show] = useState(""),
    [sort, order] = useState("name"),
    [offset, page] = useState(0),
    [focus, inspect] = useState("");
  const files = useMemo(
    () => filterChanges(entries, query, filter, sort, locale),
    [entries, query, filter, sort, locale],
  );
  const start = offset < files.length ? offset : 0;
  const visible = files.slice(start, start + 24);
  const current = visible.find((e) => e.entry_key === focus) ?? visible[0];
  const selected = new Set(c.updates.selectedKeys);
  const statuses = useMemo(
    () => new Map(entries.map((e) => [e.status, status(e)])),
    [entries],
  );
  return (
    <div className="changes-stack">
      <div className="changes-tools">
        <SearchInput
          placeholder={t("changes.search")}
          aria-label={t("changes.search")}
          value={query}
          onChange={(e) => {
            search(e.target.value);
            page(0);
          }}
        />
        <select
          aria-label={t("local.status")}
          value={filter}
          onChange={(e) => {
            show(e.target.value);
            page(0);
          }}
        >
          <option value="">
            {t("local.all")} · {entries.length}
          </option>
          {[...statuses].map(([value, label]) => (
            <option key={value} value={value}>
              {t(label)}
            </option>
          ))}
        </select>
        <select
          aria-label={t("local.sort")}
          value={sort}
          onChange={(e) => {
            order(e.target.value);
            page(0);
          }}
        >
          <option value="name">{t("local.sort.name")}</option>
          <option value="status">{t("local.sort.status")}</option>
        </select>
      </div>
      {files.length > 24 && (
        <div className="changes-tools">
          <button
            aria-label={t("changes.pageBack")}
            disabled={!start}
            onClick={() => page(start - 24)}
          >
            ←
          </button>
          {start + 1}–{start + visible.length} / {files.length}
          <button
            aria-label={t("changes.pageNext")}
            disabled={start + 24 >= files.length}
            onClick={() => page(start + 24)}
          >
            →
          </button>
        </div>
      )}
      {current ? (
        <div className="changes-split">
          <div className="changes-list">
            {visible.map((e) => (
              <div
                key={e.entry_key}
                className="changes-row"
                data-current={e === current}
              >
                {"candidate" in e && (
                  <input
                    type="checkbox"
                    aria-label={e.title}
                    disabled={
                      !e.auto_selectable ||
                      !e.candidate ||
                      e.status !== "update_available"
                    }
                    checked={selected.has(e.entry_key)}
                    onChange={() =>
                      c.editUpdates(
                        toggleUpdateSelection(c.updates, e.entry_key),
                      )
                    }
                  />
                )}
                <button
                  aria-pressed={e === current}
                  onClick={() => inspect(e.entry_key)}
                >
                  <strong>{e.title}</strong>
                  <span>
                    {e.current_version_number ?? "—"}
                    {proposed(e) && <> → {proposed(e)}</>}
                  </span>
                  <small data-state={e.status}>{t(status(e))}</small>
                </button>
              </div>
            ))}
          </div>
          <aside className="changes-details ui-card" key={current.entry_key}>
            <h3>{current.title}</h3>
            <span>
              {t("changes.current")} · {current.current_version_number ?? "—"}
            </span>
            <strong>{current.filename}</strong>
            {current.pin !== "none" && (
              <span>
                {t("previewPinned")} ·{" "}
                {t(current.pin === "file" ? "local.filename" : "local.version")}
              </span>
            )}
            {current.locally_modified && (
              <span>{t("previewLocallyModified")}</span>
            )}
            {"candidate" in current ? (
              <UpdateDetails entry={current} />
            ) : (
              <MigrationDetails item={current} c={c} />
            )}
            {current.manual_route && (
              <ProjectLink url={current.manual_route.official_url}>
                {t("previewManualOpen")}
              </ProjectLink>
            )}
          </aside>
        </div>
      ) : (
        <EmptyState>{t("changes.none")}</EmptyState>
      )}
    </div>
  );
}
function UpdateDetails({ entry }: { entry: UpdateCheckEntry }) {
  const t = useTranslate(),
    locale = useLocale();
  const [open, toggle] = useState(false);
  const candidate = entry.candidate;
  const { reasonKey } = toUpdateBlockReasonView(entry);
  return (
    <>
      {entry.current_project && (
        <small>
          {sourceName(entry.current_project.source, t)} ·{" "}
          {entry.current_project.id} / {entry.current_version?.id} /{" "}
          {entry.current_file?.external_file}
        </small>
      )}
      {reasonKey && <p>{t(reasonKey)}</p>}
      {entry.compatibility_notes.map((note) => (
        <small key={note}>
          {note === "newer_versions_incompatible_with_environment"
            ? t("changes.newerIncompatible")
            : note === "indeterminate_version_order"
              ? t("workspaceOrderUnknown")
              : note}
        </small>
      ))}
      {candidate && (
        <>
          <span>
            {t("changes.target")} · {candidate.candidate_version ?? "—"}
          </span>
          <strong>{candidate.candidate_filename}</strong>
          <small>
            {sourceName(candidate.source, t)} · {candidate.candidate_project.id}{" "}
            / {candidate.candidate_version_id.id} /{" "}
            {candidate.candidate_file_id.external_file}
          </small>
          <span>
            {typeof candidate.channel === "string"
              ? candidate.channel
              : (candidate.channel?.other ?? "—")}{" "}
            ·{" "}
            {candidate.size_bytes === null
              ? "—"
              : formatKnownBytes(String(candidate.size_bytes), locale)}
          </span>
          {entry.auto_selectable && <small>{t("changes.latest")}</small>}
          <button aria-expanded={open} onClick={() => toggle(!open)}>
            {t("projectChangelog")}
          </button>
          {open && <Changelog candidate={candidate} />}
        </>
      )}
    </>
  );
}
function Changelog({ candidate }: { candidate: VersionDiffView }) {
  const t = useTranslate();
  const { result, retry } = useProjectSource(candidate.candidate_project, 1);
  return !result ? (
    <LoadingState label={t("projectLoading")} />
  ) : !result.ok ? (
    <ErrorState error={result.error} onRetry={retry} />
  ) : (
    <VersionLookup view={result.data.view} candidate={candidate} />
  );
}
function VersionLookup({
  view,
  candidate,
}: {
  view: string;
  candidate: VersionDiffView;
}) {
  const t = useTranslate(),
    offset = useRef(0);
  const { data, result, retry, loadMore, loadingMore, moreError } =
    useProjectVersions(view, offset);
  const version = data?.versions.find(
    (v) => sourceIdKey(v.id) === sourceIdKey(candidate.candidate_version_id),
  );
  if (!result) return <LoadingState label={t("projectLoading")} />;
  if (!result.ok) return <ErrorState error={result.error} onRetry={retry} />;
  if (version)
    return (
      <VersionSupplement action="changelog" view={view} version={version} />
    );
  return (
    <>
      {moreError && <ErrorState error={moreError} />}{" "}
      {data?.next != null ? (
        <button disabled={loadingMore} onClick={() => void loadMore()}>
          {t("catalogMore")}
        </button>
      ) : (
        t("projectMissing")
      )}
    </>
  );
}
function MigrationDetails({
  item,
  c,
}: {
  item: MigrationItemAssessment;
  c: Changes;
}) {
  const t = useTranslate();
  const [choice, pick] = useState<MigrationDecisionKind>(item.chosen_decision);
  const kind = item.available_decisions.includes(choice)
    ? choice
    : item.chosen_decision;
  const [source, choose] = useState<"modrinth" | "curseforge">(
    item.target_source === "curseforge" ? "curseforge" : "modrinth",
  );
  const replace = kind === "replace_with";
  const applied = c.migration.decisions[item.entry_key];
  return (
    <>
      {item.target_filename && (
        <>
          <span>
            {t("changes.target")} · {item.target_version_number}
          </span>
          <strong>{item.target_filename}</strong>
          <small>
            {item.target_source && sourceName(item.target_source, t)} ·{" "}
            {item.target_project?.id} / {item.target_version?.id} /{" "}
            {item.target_file?.external_file}
          </small>
        </>
      )}
      {item.reason_codes.map((reason) => (
        <small key={reason}>{t(reasons[reason])}</small>
      ))}
      {item.confirmation_required && (
        <span>{t("previewActionRequiresConfirmation")}</span>
      )}
      {item.available_decisions.length > 0 && (
        <form
          className="changes-stack"
          onSubmit={(event) => {
            event.preventDefault();
            const form = new FormData(event.currentTarget);
            const id = (name: string) =>
              source === "curseforge"
                ? Number(form.get(name))
                : String(form.get(name)).trim();
            const version = { source, id: id("version") },
              file = String(form.get("file") ?? "").trim();
            const next = setMigrationEntryDecision(
              c.migration,
              item.entry_key,
              kind === "replace_with"
                ? {
                    kind,
                    project: { source, id: id("project") },
                    version,
                    file: file ? { version, external_file: file } : null,
                  }
                : { kind },
            );
            void c.calculate(next);
          }}
        >
          <label>
            {t("changes.decision")}
            <select
              value={kind}
              onChange={(e) => pick(e.target.value as MigrationDecisionKind)}
            >
              {!item.available_decisions.includes(kind) && (
                <option value={kind} disabled>
                  {t("local.status")}
                </option>
              )}
              {item.available_decisions.map((k) => (
                <option key={k} value={k}>
                  {t(`changes.${k}`)}
                </option>
              ))}
            </select>
          </label>
          {replace && (
            <>
              <label>
                {t("local.source")}
                <select
                  value={source}
                  onChange={(e) =>
                    choose(
                      e.target.value === "modrinth" ? "modrinth" : "curseforge",
                    )
                  }
                >
                  <option value="modrinth">Modrinth</option>
                  <option value="curseforge">CurseForge</option>
                </select>
              </label>
              {(["project", "version", "file"] as const).map((field) => (
                <label key={field}>
                  {t(`changes.${field}`)}
                  <input
                    name={field}
                    defaultValue={
                      applied?.kind === "replace_with"
                        ? field === "file"
                          ? applied.file?.external_file
                          : applied[field].id
                        : undefined
                    }
                    pattern={
                      source === "curseforge"
                        ? "[1-9][0-9]{0,9}"
                        : "[A-Za-z0-9._\\-]+"
                    }
                    maxLength={128}
                    required={field !== "file"}
                  />
                </label>
              ))}
            </>
          )}
          <button
            disabled={
              !item.available_decisions.includes(kind) ||
              (!replace && kind === item.chosen_decision)
            }
          >
            {t("changes.confirmFile")}
          </button>
        </form>
      )}
    </>
  );
}
