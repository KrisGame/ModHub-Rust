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
}: {
  model: DraftPreviewModel;
  compact?: boolean;
  defaultExpanded?: boolean;
}) {
  const t = useTranslate();
  const [expanded, setExpanded] = useState(defaultExpanded);
  const clearDialog = useRef<HTMLDialogElement>(null);
  const detailsButton = useRef<HTMLButtonElement>(null);
  const summary = useRef<HTMLDivElement>(null);
  const { draft, plan, isPlanStale, status, recalculating, error } = model;
  const locale =
    typeof document !== "undefined" && document.documentElement.lang
      ? document.documentElement.lang
      : "en";
  const hasItems = draft.selections.length > 0 || draft.profileId !== null;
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
          <strong>{t("previewTitle")}</strong>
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
              {t("previewRecalculating")}
            </span>
          )}
          {plan && (
            <span className="preview-estimate-inline">
              {t("previewFilesCount")}: {plan.download_estimate.files} ·{" "}
              {t("previewKnownSize")}:{" "}
              {formatKnownBytes(plan.download_estimate.known_bytes, locale)}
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
          {hasItems && (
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
          <button type="button" disabled title={t("previewReadOnlyNotice")}>
            {t("previewInstallUnavailable")}
          </button>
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
        <div className="preview-body ui-enter">
          <p className="preview-readonly-note">{t("previewReadOnlyNotice")}</p>

          <div className="preview-controls">
            <fieldset className="preview-fieldset">
              <legend>{t("previewEnvironment")}</legend>
              <label>
                {t("catalogGameVersion")}
                <input
                  disabled={!!draft.profileId}
                  value={draft.gameVersion}
                  maxLength={32}
                  onChange={(event) => model.setGameVersion(event.target.value)}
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
                <input
                  value={draft.datapackWorld}
                  maxLength={64}
                  placeholder={t("previewDatapackWorldPlaceholder")}
                  onChange={(event) =>
                    model.setDatapackWorld(event.target.value)
                  }
                />
              </label>
            </fieldset>

            <fieldset className="preview-fieldset">
              <legend>{t("previewPolicy")}</legend>
              <label>
                {t("previewChannelPolicy")}
                <select
                  value={draft.policy.channels}
                  onChange={(event) =>
                    model.setChannelPolicy(event.target.value as ChannelPolicy)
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
            <div className="preview-plan-content">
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
                <h3>{t("previewActions")}</h3>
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
                            .map((r) => `${r.field}:${r.code}`)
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
  action,
  locale,
  isPlanStale,
  onConfirm,
}: {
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
          {t(actionKindLabels[action.kind])}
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
            {cause}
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
          </ProjectLink>
        </div>
      )}

      {action.confirmation && (
        <div className="preview-action-cta">
          <span>{action.confirmation.reasons.join(", ")}</span>{" "}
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
              <dt>Target ID</dt>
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
              <dt>Version order</dt>
              <dd>
                <code>{action.version_order}</code>
              </dd>
            </>
          )}
          {action.target_provenance?.official_url && (
            <>
              <dt>Source URL</dt>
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
        <code>{item.role}</code> · <strong>{targetLabel}</strong>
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
          onClick={() => onToggle(item.choice!)}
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

function AlternativeRow({
  alternative,
  onApply,
}: {
  alternative: AlternativeDto;
  onApply: DraftPreviewModel["applyAlternative"];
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
      <button type="button" onClick={() => onApply(alternative)}>
        {t("previewApplyAlternative")}
      </button>
    </li>
  );
}
