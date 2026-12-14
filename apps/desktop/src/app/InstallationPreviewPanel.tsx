import type { Installation } from "./useInstallation";
import { usePreflightLabel } from "./preflight-progress";
import { installPhaseMessageKey } from "../shared/ipc/updates";
import { useRef, useState } from "react";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import type { TranslationKey } from "../shared/i18n/messages";
import { sourceIdKey, sources } from "../shared/ipc/catalog";
import type { Source } from "../shared/ipc/catalog";
import { formatKnownBytes } from "../shared/ipc/preview";
import type {
  AlternativeDto,
  ChannelPolicy,
  PlanStatus,
  PreviewLoader,
  PreviewRelationshipDto,
  PreviewSide,
  ReconciledActionDto,
  ReconciledActionKind,
} from "../shared/ipc/preview";
import { ErrorState, LoadingState } from "../shared/ui/RequestStatus";
import { ContextPanel, Dialog } from "../shared/ui/Spatial";
import { sourceName } from "./CatalogFilters";
import type { DraftPreviewModel } from "./draft-preview";
import { ProjectLink } from "./ProjectDescription";

const loaderOptions: { value: PreviewLoader; label: string }[] = [
  { value: "fabric", label: "Fabric" },
  { value: "forge", label: "Forge" },
  { value: "neo_forge", label: "NeoForge" },
  { value: "quilt", label: "Quilt" },
];

const channelOptions: { value: ChannelPolicy; label: TranslationKey }[] = [
  { value: "release_only", label: "previewChannelReleaseOnly" },
  { value: "include_beta", label: "previewChannelIncludeBeta" },
  { value: "include_alpha", label: "previewChannelIncludeAlpha" },
];

const statusLabels: Record<PlanStatus, TranslationKey> = {
  fully_resolved: "previewStatusFullyResolved",
  partially_resolved: "previewStatusPartiallyResolved",
  blocked: "previewStatusBlocked",
};

const actionKindLabels: Record<ReconciledActionKind, TranslationKey> = {
  install: "previewActionInstall",
  keep: "previewActionKeep",
  upgrade: "previewActionUpgrade",
  downgrade: "previewActionDowngrade",
  replace: "previewActionReplace",
  remove: "previewActionRemove",
  manual: "previewActionManual",
  requires_confirmation: "previewActionRequiresConfirmation",
  conflict: "previewActionConflict",
  unavailable: "previewActionUnavailable",
};

const coverageLabels = {
  complete: "previewCoverageComplete",
  partial: "previewCoveragePartial",
  unavailable: "previewCoverageUnavailable",
} as const;

export function InstallationPreviewPanel({
  model,
  compact = false,
  defaultExpanded = false,
  workspace,
}: {
  model: DraftPreviewModel;
  workspace?: Installation;
  compact?: boolean;
  defaultExpanded?: boolean;
}) {
  const t = useTranslate();
  const stage = usePreflightLabel();
  const [expanded, setExpanded] = useState(defaultExpanded);
  const clearDialog = useRef<HTMLDialogElement>(null);
  const detailsButton = useRef<HTMLButtonElement>(null);
  const summary = useRef<HTMLDivElement>(null);
  const { draft, isPlanStale, status, recalculating, error } = model;
  const plan =
    workspace && !draft.selections.length && !draft.removals.length
      ? null
      : model.plan;
  const locale =
    typeof document !== "undefined" && document.documentElement.lang
      ? document.documentElement.lang
      : "en";
  const hasItems =
    draft.selections.length > 0 ||
    draft.removals.length > 0 ||
    (!workspace && draft.profileId !== null);
  const showBody = expanded || compact;
  const activeAllowedSources = draft.policy.allowed_sources ?? [...sources];

  function toggleAllowedSource(source: Source, checked: boolean) {
    const current = new Set(activeAllowedSources);
    if (checked) {
      current.add(source);
    } else {
      current.delete(source);
    }
    const next = sources.filter((entry) => current.has(entry));
    model.setAllowedSources(next.length === sources.length ? null : next);
  }

  return (
    <ContextPanel
      className={
        compact ? "preview-panel preview-panel-compact" : "preview-panel"
      }
      aria-label={t("previewTitle")}
    >
      <div className="preview-summary-bar" ref={summary} tabIndex={-1}>
        <div className="preview-summary-main">
          <strong>{workspace?.profile?.name ?? t("previewTitle")}</strong>
          {workspace && hasItems && !workspace.failed && (
            <small>
              {t(workspace.saved ? "discoverySaved" : "workspaceSaving")}
            </small>
          )}
          <span className="preview-count">{draft.selections.length}</span>
          {plan && (
            <span
              className={`ui-badge preview-status-badge preview-status-${plan.status}`}
              data-plan-status={plan.status}
            >
              {t(statusLabels[plan.status])}
            </span>
          )}
          {recalculating && (
            <span className="preview-recalculating" role="status">
              {t(stage ?? "previewRecalculating")}
            </span>
          )}
          {plan && (
            <span className="preview-estimate-inline">
              {t("previewFilesCount")}: {plan.download_estimate.files} ·{" "}
              {t("previewKnownSize")}:{" "}
              {plan.download_estimate.unknown_sizes > 0 &&
              plan.download_estimate.known_bytes === "0"
                ? "—"
                : formatKnownBytes(plan.download_estimate.known_bytes, locale)}
              {plan.download_estimate.unknown_sizes > 0 && (
                <>
                  {" "}
                  · {t("previewUnknownSizes")}:{" "}
                  {plan.download_estimate.unknown_sizes}
                </>
              )}
            </span>
          )}
        </div>
        <div className="preview-summary-actions">
          {recalculating && (
            <button type="button" onClick={model.cancelPreview}>
              {t("previewCancel")}
            </button>
          )}
          {hasItems && !workspace?.busy && (
            <button
              type="button"
              onClick={() => clearDialog.current?.showModal()}
            >
              {t("previewClearDraft")}
            </button>
          )}
          {!compact && (
            <button
              type="button"
              ref={detailsButton}
              aria-expanded={expanded}
              onClick={() => setExpanded((v) => !v)}
            >
              {t(expanded ? "previewCollapse" : "previewExpand")}
            </button>
          )}
          {workspace ? (
            <ApplyBar workspace={workspace} />
          ) : (
            <button type="button" disabled title={t("previewReadOnlyNotice")}>
              {t("previewInstallUnavailable")}
            </button>
          )}
        </div>
      </div>
      <Dialog ref={clearDialog} title={t("previewClearTitle")}>
        <p>{t("previewClearDescription")}</p>
        <div className="ui-dialog-actions">
          <button
            type="button"
            autoFocus
            onClick={() => clearDialog.current?.close()}
          >
            {t("previewKeepDraft")}
          </button>
          <button
            type="button"
            onClick={() => {
              clearDialog.current?.close();
              (detailsButton.current ?? summary.current)?.focus({
                preventScroll: true,
              });
              model.clearDraft();
            }}
          >
            {t("previewClearDraft")}
          </button>
        </div>
      </Dialog>

      {showBody && (
        <div className="preview-body ui-enter" inert={workspace?.busy}>
          {!workspace ? (
            <p className="preview-readonly-note">
              {t("previewReadOnlyNotice")}
            </p>
          ) : !draft.profileId ? (
            <p>{t("workspaceFree")}</p>
          ) : plan && !plan.plan_id && draft.selections.length > 0 ? (
            <p className="preview-meta-note">{t("workspaceBlocked")}</p>
          ) : null}
          <details open={!workspace}>
            <summary>
              {t("previewEnvironment")} · {draft.gameVersion} / {draft.loader} ·{" "}
              {t("previewPolicy")}
            </summary>

            <div className="preview-controls">
              <fieldset className="preview-fieldset">
                <legend>{t("previewEnvironment")}</legend>
                <label>
                  {t("catalogGameVersion")}
                  <input
                    disabled={!!draft.profileId}
                    value={draft.gameVersion}
                    maxLength={32}
                    onChange={(event) =>
                      model.setGameVersion(event.target.value)
                    }
                  />
                </label>
                <label>
                  {t("catalogLoader")}
                  <select
                    disabled={!!draft.profileId}
                    value={draft.loader}
                    onChange={(event) =>
                      model.setLoader(event.target.value as PreviewLoader)
                    }
                  >
                    {draft.loader === "vanilla" && (
                      <option value="vanilla">Vanilla</option>
                    )}
                    {loaderOptions.map((item) => (
                      <option key={item.value} value={item.value}>
                        {item.label}
                      </option>
                    ))}
                  </select>
                </label>
                <label>
                  {t("catalogEnvironment")}
                  <select
                    disabled={!!draft.profileId}
                    value={draft.side ?? ""}
                    onChange={(event) =>
                      model.setSide(
                        event.target.value === ""
                          ? null
                          : (event.target.value as PreviewSide),
                      )
                    }
                  >
                    <option value="">{t("catalogAny")}</option>
                    <option value="client">{t("catalogClient")}</option>
                    <option value="server">{t("catalogServer")}</option>
                  </select>
                </label>
                <label>
                  {t("previewDatapackWorld")}
                  {workspace?.profile ? (
                    <select
                      value={draft.datapackWorld}
                      onChange={(event) =>
                        model.setDatapackWorld(event.target.value)
                      }
                    >
                      <option value="">—</option>
                      {workspace.worlds.map((w) => (
                        <option key={w}>{w}</option>
                      ))}
                    </select>
                  ) : (
                    <input
                      value={draft.datapackWorld}
                      maxLength={64}
                      placeholder={t("previewDatapackWorldPlaceholder")}
                      onChange={(event) =>
                        model.setDatapackWorld(event.target.value)
                      }
                    />
                  )}
                </label>
              </fieldset>

              <fieldset className="preview-fieldset">
                <legend>{t("previewPolicy")}</legend>
                <label>
                  {t("previewChannelPolicy")}
                  <select
                    value={draft.policy.channels}
                    onChange={(event) =>
                      model.setChannelPolicy(
                        event.target.value as ChannelPolicy,
                      )
                    }
                  >
                    {channelOptions.map((item) => (
                      <option key={item.value} value={item.value}>
                        {t(item.label)}
                      </option>
                    ))}
                  </select>
                </label>
                <div
                  className="preview-source-checks"
                  role="group"
                  aria-label={t("previewAllowedSources")}
                >
                  {sources.map((source) => (
                    <label key={source}>
                      <input
                        type="checkbox"
                        checked={activeAllowedSources.includes(source)}
                        onChange={(event) =>
                          toggleAllowedSource(source, event.target.checked)
                        }
                      />
                      {sourceName(source, t)}
                    </label>
                  ))}
                </div>
                <label>
                  {t("previewPreferredSource")}
                  <select
                    value={draft.policy.preferred_source ?? ""}
                    onChange={(event) =>
                      model.setPreferredSource(
                        event.target.value === ""
                          ? null
                          : (event.target.value as Source),
                      )
                    }
                  >
                    <option value="">{t("catalogAny")}</option>
                    {sources.map((source) => (
                      <option key={source} value={source}>
                        {sourceName(source, t)}
                      </option>
                    ))}
                  </select>
                </label>
                <label className="preview-checkbox">
                  <input
                    type="checkbox"
                    checked={draft.policy.allow_source_alternatives}
                    onChange={(event) =>
                      model.setAllowSourceAlternatives(event.target.checked)
                    }
                  />
                  {t("previewAllowSourceAlternatives")}
                </label>
                <label className="preview-checkbox">
                  <input
                    type="checkbox"
                    checked={draft.policy.replace_compatible_installed}
                    onChange={(event) =>
                      model.setReplaceCompatibleInstalled(event.target.checked)
                    }
                  />
                  {t("previewReplaceCompatible")}
                </label>
              </fieldset>
            </div>
          </details>
          {workspace && model.plan?.profile_snapshot?.entries.length ? (
            <details>
              <summary>
                {t("workspaceFiles")} ·{" "}
                {model.plan.profile_snapshot.entries.length}
              </summary>
              <ul className="preview-list install-review">
                {model.plan.profile_snapshot.entries.map((entry) => {
                  const removing = draft.removals.some(
                    (r) => r.kind === "by_key" && r.key === entry.key,
                  );
                  return (
                    <li key={entry.key} className="preview-list-item">
                      <span>
                        {entry.relative_path} · {t(`local.pin.${entry.pin}`)}
                      </span>
                      <button
                        aria-pressed={removing}
                        disabled={isPlanStale || recalculating}
                        onClick={() =>
                          removing
                            ? model.cancelRemoval(entry.key)
                            : model.requestRemoval(entry.key)
                        }
                      >
                        {t(removing ? "previewCancel" : "previewActionRemove")}
                      </button>
                    </li>
                  );
                })}
              </ul>
            </details>
          ) : null}
          {!hasItems && <p className="preview-empty">{t("previewEmpty")}</p>}

          {draft.selections.length > 0 && (
            <div className="preview-section">
              <h3>{t("previewSelections")}</h3>
              <ul className="preview-list">
                {draft.selections.map((item) => {
                  const key = sourceIdKey(item.project);
                  return (
                    <li key={key} className="preview-list-item">
                      <span>
                        <strong>{item.title}</strong> · {item.versionLabel}
                        {item.filename ? ` (${item.filename})` : ""}
                      </span>
                      {workspace && (
                        <label>
                          {t("workspacePin")}{" "}
                          <select
                            value={item.pin ?? "none"}
                            onChange={(event) =>
                              workspace.model.setPin(
                                key,
                                event.target.value === "version"
                                  ? "version"
                                  : event.target.value === "file"
                                    ? "file"
                                    : "none",
                              )
                            }
                          >
                            {(["none", "version", "file"] as const).map(
                              (mode) => (
                                <option key={mode} value={mode}>
                                  {t(`local.pin.${mode}`)}
                                </option>
                              ),
                            )}
                          </select>
                        </label>
                      )}
                      <button
                        type="button"
                        onClick={() => model.removeSelection(key)}
                      >
                        {t("previewRemoveSelection")}
                      </button>
                    </li>
                  );
                })}
              </ul>
            </div>
          )}

          {status === "loading" && !plan && (
            <LoadingState label={t("previewRecalculating")} />
          )}

          {status === "cancelled" && !plan && (
            <div className="preview-notice" role="status">
              <p>{t("previewCancelled")}</p>
              <button type="button" onClick={model.retry}>
                {t("retry")}
              </button>
            </div>
          )}

          {error && <ErrorState error={error} onRetry={model.retry} />}

          {plan && (
            <div
              className="preview-plan-content"
              inert={
                !!workspace &&
                (isPlanStale || recalculating || status !== "ready")
              }
            >
              {isPlanStale && !recalculating && (
                <div className="preview-warning" role="alert">
                  <p>{t("previewStalePlan")}</p>
                  <button type="button" onClick={model.retry}>
                    {t("retry")}
                  </button>
                </div>
              )}
              {plan.status === "partially_resolved" && (
                <p className="preview-warning" role="status">
                  {t("previewPartialNote")}
                </p>
              )}
              {plan.status === "fully_resolved" && (
                <p className="preview-meta-note">{t("previewMetadataNote")}</p>
              )}
              {plan.datapack_world_required && (
                <p className="preview-warning" role="alert">
                  {t("previewDatapackWorldRequired")}
                </p>
              )}

              {plan.rejected_confirmations.length > 0 && (
                <div className="preview-section preview-warning" role="alert">
                  <h4>{t("previewRejectedConfirmations")}</h4>
                  <ul className="preview-list">
                    {plan.rejected_confirmations.map((rej, idx) => (
                      <li key={idx}>
                        <code>{rej.reason}</code>
                      </li>
                    ))}
                  </ul>
                </div>
              )}

              <div className="preview-section">
                <h3>
                  {t("previewActions")} · {plan.actions.length}
                </h3>
                <small>
                  {t("previewReverseCoverage")} ·{" "}
                  {t(coverageLabels[plan.reverse_coverage])}
                </small>
                {workspace ? (
                  <PlanActions
                    actions={plan.actions}
                    roots={draft.selections.map((s) => sourceIdKey(s.project))}
                    locale={locale}
                    stale={isPlanStale || recalculating || status !== "ready"}
                    confirm={model.confirmAction}
                  />
                ) : (
                  <ul className="preview-list">
                    {plan.actions.map((action, index) => (
                      <ActionRow
                        key={index}
                        action={action}
                        locale={locale}
                        isPlanStale={isPlanStale}
                        onConfirm={model.confirmAction}
                      />
                    ))}
                  </ul>
                )}
              </div>

              {plan.relationships.length > 0 && (
                <div className="preview-section">
                  <h3>{t("previewRelationships")}</h3>
                  <ul className="preview-list">
                    {plan.relationships.map((rel, index) => (
                      <RelationshipRow
                        key={index}
                        item={rel}
                        onToggle={model.toggleRelationshipChoice}
                      />
                    ))}
                  </ul>
                </div>
              )}

              {(plan.issues.length > 0 ||
                plan.compatibility_findings.length > 0) && (
                <div className="preview-section">
                  <h3>{t("previewIssues")}</h3>
                  <ul className="preview-list">
                    {plan.issues.map((issue, idx) => (
                      <li key={`issue-${idx}`} className="preview-list-item">
                        <code>{issue.code}</code>
                        {issue.detail && <span> · {issue.detail}</span>}
                      </li>
                    ))}
                    {plan.compatibility_findings.map((finding, idx) => (
                      <li key={`compat-${idx}`} className="preview-list-item">
                        <span>
                          <strong>{finding.state}</strong> ·{" "}
                          <code>{finding.subject}</code>
                        </span>
                        <span>
                          {finding.reasons
                            .map((r) =>
                              [
                                `${r.field}:${r.code}`,
                                ...(r.field === "mod_ids" ? r.expected : []),
                              ].join(" · "),
                            )
                            .join(", ")}
                        </span>
                      </li>
                    ))}
                  </ul>
                </div>
              )}

              {(plan.alternatives.length > 0 ||
                plan.alternative_search.incomplete.length > 0) && (
                <div className="preview-section">
                  <h3>{t("previewAlternatives")}</h3>
                  {plan.alternative_search.incomplete.length > 0 && (
                    <p className="preview-meta-note">
                      {t("previewAlternativeSearchIncomplete")} (
                      {plan.alternative_search.incomplete.join(", ")})
                    </p>
                  )}
                  <ul className="preview-list">
                    {plan.alternatives.map((alt, idx) => (
                      <AlternativeRow
                        key={idx}
                        alternative={alt}
                        onApply={model.applyAlternative}
                      />
                    ))}
                  </ul>
                </div>
              )}

              {plan.orphan_suggestions.length > 0 && (
                <div className="preview-section">
                  <h3>{t("previewOrphans")}</h3>
                  <p className="preview-meta-note">{t("previewOrphansNote")}</p>
                  <ul className="preview-list">
                    {plan.orphan_suggestions.map((orphan) => (
                      <li
                        key={orphan.installed.key}
                        className="preview-list-item"
                      >
                        <span>
                          <strong>{orphan.installed.filename}</strong> ·{" "}
                          {t("previewReverseCoverage")}:{" "}
                          {t(coverageLabels[orphan.reverse_impact.coverage])}
                        </span>
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </div>
          )}
        </div>
      )}
    </ContextPanel>
  );
}

function ActionRow({
  disabling,
  action,
  locale,
  isPlanStale,
  onConfirm,
}: {
  disabling?: boolean;
  action: ReconciledActionDto;
  locale: string;
  isPlanStale: boolean;
  onConfirm: DraftPreviewModel["confirmAction"];
}) {
  const t = useTranslate();
  const label =
    action.target_filename ??
    action.installed?.filename ??
    (action.target ? sourceIdKey(action.target.project) : action.kind);

  return (
    <li className={`preview-action preview-action-${action.kind}`}>
      <div className="preview-action-head">
        <span className="preview-badge">
          {t(disabling ? "changes.disable" : actionKindLabels[action.kind])}
        </span>
        <strong>{label}</strong>
        {action.target_version_number && (
          <span className="preview-muted">{action.target_version_number}</span>
        )}
        <span className="preview-location">
          {t("previewTargetLocation")}:{" "}
          <code>{action.target_location.path_label}</code>
        </span>
        {action.target_size_bytes !== null && (
          <span className="preview-muted">
            {formatKnownBytes(String(action.target_size_bytes), locale)}
          </span>
        )}
      </div>

      <div className="preview-action-badges">
        {action.installed?.pin && action.installed.pin !== "none" && (
          <span className="preview-tag">{t("previewPinned")}</span>
        )}
        {action.installed?.origin === "manual" && (
          <span className="preview-tag">{t("previewManualFile")}</span>
        )}
        {action.installed?.origin === "unknown" && (
          <span className="preview-tag">{t("previewUnknownOrigin")}</span>
        )}
        {action.installed?.locally_modified && (
          <span className="preview-tag">{t("previewLocallyModified")}</span>
        )}
        {action.installed && !action.installed.in_lockfile && (
          <span className="preview-tag">{t("previewUntracked")}</span>
        )}
        {action.causes.map((cause) => (
          <code key={cause} className="preview-cause">
            {disabling && cause === "user_requested_removal"
              ? t("changes.disable")
              : describe(cause, t)}
          </code>
        ))}
        {action.conflict_reasons.map((reason) => (
          <code key={reason} className="preview-cause preview-cause-conflict">
            {reason}
          </code>
        ))}
      </div>

      {action.manual_download && (
        <div className="preview-action-cta">
          <code>{action.manual_download.reason}</code>{" "}
          <ProjectLink url={action.manual_download.official_url}>
            {t("previewManualOpen")}
          </ProjectLink>{" "}
          <span>{t("workspaceManual")}</span>
        </div>
      )}

      {action.confirmation && (
        <div className="preview-action-cta">
          {action.installed && <strong>{action.installed.filename} → </strong>}
          <strong>
            {disabling
              ? t("changes.disable")
              : action.proposed_kind &&
                  Object.hasOwn(actionKindLabels, action.proposed_kind)
                ? t(
                    actionKindLabels[
                      action.proposed_kind as ReconciledActionKind
                    ],
                  )
                : action.proposed_kind}
          </strong>
          <span>
            {action.confirmation.reasons
              .map((reason) => describe(reason, t))
              .join(", ")}
          </span>{" "}
          {action.confirmed ? (
            <span className="preview-tag">{t("previewConfirmed")}</span>
          ) : (
            <button
              type="button"
              disabled={isPlanStale}
              onClick={() => onConfirm(action.confirmation!.token)}
            >
              {t("previewConfirmAction")}
            </button>
          )}
        </div>
      )}

      <details className="preview-details">
        <summary>{t("previewDetails")}</summary>
        <dl className="preview-details-list">
          {action.target && (
            <>
              <dt>{t("previewTargetLocation")} ID</dt>
              <dd>
                <code>
                  {sourceIdKey(action.target.project)} /{" "}
                  {sourceIdKey(action.target.version)}
                </code>
              </dd>
            </>
          )}
          {action.version_order && (
            <>
              <dt>{t("workspaceOrder")}</dt>
              <dd>
                <code>{action.version_order}</code>
              </dd>
            </>
          )}
          {action.target_provenance?.official_url && (
            <>
              <dt>URL</dt>
              <dd>
                <ProjectLink url={action.target_provenance.official_url}>
                  {action.target_provenance.official_url}
                </ProjectLink>
              </dd>
            </>
          )}
          {action.reverse_impact && (
            <>
              <dt>{t("previewReverseCoverage")}</dt>
              <dd>
                {t(coverageLabels[action.reverse_impact.coverage])}
                {action.reverse_impact.dependents.length > 0 && (
                  <span>
                    {" "}
                    · {t("previewDependents")}:{" "}
                    {action.reverse_impact.dependents
                      .map((d) => `${d.installed_key} (${d.kind})`)
                      .join(", ")}
                  </span>
                )}
              </dd>
            </>
          )}
        </dl>
      </details>
    </li>
  );
}

function RelationshipRow({
  item,
  onToggle,
}: {
  item: PreviewRelationshipDto;
  onToggle: DraftPreviewModel["toggleRelationshipChoice"];
}) {
  const t = useTranslate();
  const isInferred = item.relationship.existence === "inferred";
  const targetLabel =
    item.relationship.label ??
    (item.to_project
      ? sourceIdKey(item.to_project)
      : item.relationship.target.project
        ? sourceIdKey(item.relationship.target.project)
        : (item.relationship.target.declared_mod_id ??
          item.relationship.target.filename ??
          t("relationUnresolved")));

  return (
    <li className="preview-list-item">
      <span>
        <code>
          {sourceIdKey(item.from_project)} → {t(`role.${item.role}`)}
        </code>{" "}
        {!isInferred && t("relationDeclared")} · <strong>{targetLabel}</strong>
        {isInferred && (
          <span className="preview-tag" data-inferred="true">
            {t("relationInferred")}
          </span>
        )}
        {isInferred && item.selected_by_user && (
          <span className="preview-muted"> ({t("previewInferredNote")})</span>
        )}
      </span>
      {item.selectable && item.choice && (
        <button
          type="button"
          aria-pressed={item.selected_by_user}
          onClick={() => onToggle({ ...item.choice!, inferred: isInferred })}
        >
          {t(
            item.selected_by_user
              ? "previewRelationshipIncluded"
              : "previewRelationshipInclude",
          )}
        </button>
      )}
    </li>
  );
}

export function AlternativeRow({
  alternative,
  onApply,
}: {
  alternative: AlternativeDto;
  onApply?: DraftPreviewModel["applyAlternative"];
}) {
  const t = useTranslate();
  const change = alternative.change;
  const summary =
    change.kind === "replace_root"
      ? `${sourceIdKey(change.from.project)} → ${sourceIdKey(change.to.project)} (${sourceIdKey(change.to.version)})`
      : change.kind === "select_dependency"
        ? `${sourceIdKey(change.to.project)} (${sourceIdKey(change.to.version)})`
        : `omit ${change.choice.target.project ? sourceIdKey(change.choice.target.project) : "relationship"}`;

  return (
    <li className="preview-list-item">
      <span>
        <code>{change.kind}</code> · {summary}
      </span>
      {onApply && (
        <button type="button" onClick={() => onApply(alternative)}>
          {t("previewApplyAlternative")}
        </button>
      )}
    </li>
  );
}

function ApplyBar({ workspace: w }: { workspace: Installation }) {
  const t = useTranslate();
  const dialog = useRef<HTMLDialogElement>(null);
  const [review, setReview] = useState<string>();
  const plan = w.model.plan;
  const phase = w.view?.phase;
  return (
    <>
      {w.busy ? (
        <div className="install-progress" role="status">
          <progress />
          {t(
            phase && phase !== "completed" && phase !== "preparing"
              ? installPhaseMessageKey(phase)
              : phase === "completed"
                ? "install.recovery.finalizing_commit"
                : "workspaceBusy",
          )}
          {w.view?.cancellable && (
            <button onClick={() => void w.cancel()}>
              {t("previewCancel")}
            </button>
          )}
          {w.cancelFailed && t("workspaceCancel")}
        </div>
      ) : (
        <>
          {w.outcome && (
            <strong role="status">
              {t(
                w.outcome === "done"
                  ? "workspaceDone"
                  : w.outcome === "cancelled"
                    ? "activity.install.cancelled"
                    : w.outcome === "needs_repair"
                      ? "install.recovery.needs_repair"
                      : "workspaceError",
              )}
            </strong>
          )}
          {w.profile && (
            <a href={"#profiles/" + w.profile.id}>{t("profiles.workspace")}</a>
          )}
          {w.profile &&
            !w.model.recalculating &&
            (w.saved &&
            !w.model.isPlanStale &&
            plan?.status === "partially_resolved" &&
            w.model.draft.selections.some((s) => s.kind === "mod") ? (
              <button className="install-preflight" onClick={w.model.preflight}>
                {t("preflight.check")}
              </button>
            ) : (
              <button onClick={w.model.retry}>{t("workspaceRefresh")}</button>
            ))}
          <button
            className="install-primary"
            disabled={!w.canApply}
            onClick={() => {
              setReview(plan?.plan_id ?? undefined);
              dialog.current?.showModal();
            }}
          >
            {t("workspaceApply")}
          </button>
        </>
      )}
      <Dialog ref={dialog} title={t("workspaceApply")}>
        <strong>
          {w.profile?.name} · {w.profile?.game_version} / {w.profile?.loader}
        </strong>
        <p>{t("workspaceImpact")}</p>
        {review && review === plan?.plan_id ? (
          <ul className="install-review">
            {plan.actions
              .filter((a) => a.kind !== "keep")
              .map((a, i) => (
                <li key={i}>
                  {t(actionKindLabels[a.kind])} · {a.installed?.filename}
                  {a.installed && a.target_filename && " → "}
                  {a.target_filename} · {a.target_location.path_label}
                </li>
              ))}
          </ul>
        ) : (
          <p>{t("workspaceBlocked")}</p>
        )}
        <div className="ui-dialog-actions">
          <button onClick={() => dialog.current?.close()}>
            {t("previewCancel")}
          </button>
          <button
            className="install-primary"
            disabled={!w.canApply || !review || review !== plan?.plan_id}
            onClick={() => {
              dialog.current?.close();
              if (review) void w.apply(review);
            }}
          >
            {t("workspaceCommit")}
          </button>
        </div>
      </Dialog>
    </>
  );
}

export function PlanActions({
  disabledKeys,
  actions,
  roots,
  locale,
  stale,
  confirm,
}: {
  disabledKeys?: ReadonlySet<string>;
  actions: ReconciledActionDto[];
  roots: string[];
  locale: string;
  stale: boolean;
  confirm: DraftPreviewModel["confirmAction"];
}) {
  const t = useTranslate();
  const [index, select] = useState(0);
  const selected = Math.min(index, actions.length - 1);
  const action = actions[selected];
  if (!action) return null;
  const start = Math.floor(selected / 24) * 24;
  const keys = new Set(roots);
  return (
    <div className="install-split">
      <div className="install-actions">
        {actions.length > 24 && (
          <div>
            <button disabled={!start} onClick={() => select(start - 24)}>
              ←
            </button>{" "}
            {start + 1}–{Math.min(start + 24, actions.length)} /{" "}
            {actions.length}{" "}
            <button
              disabled={start + 24 >= actions.length}
              onClick={() => select(start + 24)}
            >
              →
            </button>
          </div>
        )}
        {actions.slice(start, start + 24).map((a, i) => (
          <button
            key={i}
            aria-pressed={i + start === selected}
            onClick={() => select(i + start)}
          >
            <small>
              {t(
                a.target && keys.has(sourceIdKey(a.target.project))
                  ? "previewSelections"
                  : "workspaceAuto",
              )}{" "}
              ·{" "}
              {t(
                a.installed && disabledKeys?.has(a.installed.key)
                  ? "changes.disable"
                  : actionKindLabels[a.kind],
              )}
            </small>
            <strong>
              {a.target_filename ??
                a.installed?.filename ??
                (a.target ? sourceIdKey(a.target.project) : a.kind)}
            </strong>
          </button>
        ))}
      </div>
      <ul className="preview-list">
        <ActionRow
          disabling={
            !!action.installed && disabledKeys?.has(action.installed.key)
          }
          key={selected}
          action={action}
          locale={locale}
          isPlanStale={stale}
          onConfirm={confirm}
        />
      </ul>
    </div>
  );
}

function describe(code: string, t: ReturnType<typeof useTranslate>) {
  const labels: Record<string, TranslationKey> = {
    user_selection: "previewSelections",
    required_dependency: "role.required",
    compatible_installed_preserved: "previewActionKeep",
    protected_installed_preserved: "previewActionKeep",
    version_upgrade: "previewActionUpgrade",
    version_downgrade: "previewActionDowngrade",
    conflicting_dependency_replacement: "previewActionReplace",
    policy_replacement: "previewReplaceCompatible",
    user_requested_removal: "previewActionRemove",
    manual_download_required: "previewActionManual",
    confirmation_required: "previewActionRequiresConfirmation",
    unresolved_conflict: "previewActionConflict",
    artifact_unavailable: "previewActionUnavailable",
    pinned_version: "updates.block.pinned_version",
    pinned_file: "updates.block.pinned_file",
    manual_file: "previewManualFile",
    unknown_origin: "previewUnknownOrigin",
    locally_modified: "previewLocallyModified",
    untracked_file: "previewUntracked",
    indeterminate_version_order: "workspaceOrderUnknown",
    incomplete_reverse_dependencies: "workspacePartial",
    source_switch: "workspaceSourceSwitch",
  };
  return Object.hasOwn(labels, code) && labels[code] ? t(labels[code]) : code;
}
