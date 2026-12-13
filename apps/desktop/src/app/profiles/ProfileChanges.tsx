import { useLayoutEffect, useRef, useState } from "react";
import { useTranslate, useLocale } from "../../shared/i18n/LocaleProvider";
import type { TranslationKey } from "../../shared/i18n/messages";
import type { Profile, ProfileLoader } from "../../shared/ipc/profiles";
import { sourceIdKey } from "../../shared/ipc/catalog";
import { formatKnownBytes, type ChannelPolicy } from "../../shared/ipc/preview";
import {
  installPhaseMessageKey,
  type ProfileMigrationPreviewDto,
} from "../../shared/ipc/updates";
import { cancelProfilePlan } from "../../shared/ipc/updates";
import { Dialog } from "../../shared/ui/Spatial";
import { ErrorState } from "../../shared/ui/RequestStatus";
import { activityStore, useActivity } from "../activity-store";
import { PlanActions, AlternativeRow } from "../InstallationPreviewPanel";
import {
  clearUpdateSelection,
  selectAllEligibleUpdates,
  setMigrationTargetEnvironment,
} from "../profile-updates";
import { loaderNames, loaders } from "./profile-library";
import { ChangeFiles } from "./ChangeFiles";
import {
  executable,
  useProfileChanges,
  type Changes,
  type Preview,
} from "./useProfileChanges";
import "./changes.css";

const messages: Record<string, TranslationKey> = {
  concurrent_change_detected: "changes.stale",
  incomplete_snapshot: "changes.partial",
  manual_resolution_required: "changes.manual_resolution",
  dependency_conflict: "changes.conflict",
  confirmation_required: "previewActionRequiresConfirmation",
  plan_blocked: "previewStatusBlocked",
  incomplete_dependency_graph: "previewStatusPartiallyResolved",
  manual_download_required: "updates.block.manual_download_required",
  profile_busy: "updates.block.profile_busy",
  profile_needs_repair: "profiles.repairHint",
  cross_loader_not_guaranteed: "changes.manual",
  artifact_unavailable: "previewActionUnavailable",
  no_applicable_updates: "changes.empty",
};
function Notes({ codes }: { codes: string[] }) {
  const t = useTranslate();
  return (
    <>
      {codes.map((code) => (
        <small className="changes-warning" key={code}>
          {Object.hasOwn(messages, code) ? t(messages[code]) : code}
        </small>
      ))}
    </>
  );
}
function Policy({ c }: { c: Changes }) {
  const t = useTranslate(),
    p = c.updates.policy;
  return (
    <details>
      <summary>{t("changes.policy")}</summary>
      <div className="changes-tools">
        <label>
          {t("previewChannelPolicy")}
          <select
            value={p.channels}
            onChange={(e) =>
              c.policy({ ...p, channels: e.target.value as ChannelPolicy })
            }
          >
            <option value="release_only">
              {t("previewChannelReleaseOnly")}
            </option>
            <option value="include_beta">
              {t("previewChannelIncludeBeta")}
            </option>
            <option value="include_alpha">
              {t("previewChannelIncludeAlpha")}
            </option>
          </select>
        </label>
        <label>
          {t("previewAllowedSources")}
          <select
            value={p.allowed_sources?.[0] ?? ""}
            onChange={(e) =>
              c.policy({
                ...p,
                allowed_sources: e.target.value
                  ? [e.target.value === "modrinth" ? "modrinth" : "curseforge"]
                  : null,
              })
            }
          >
            <option value="">{t("local.all")}</option>
            <option value="modrinth">Modrinth</option>
            <option value="curseforge">CurseForge</option>
          </select>
        </label>
        <label>
          {t("previewDatapackWorld")}
          <input
            value={c.world}
            placeholder={t("previewDatapackWorldPlaceholder")}
            onChange={(e) => c.setWorld(e.target.value)}
          />
        </label>
        <label>
          <input
            type="checkbox"
            checked={p.allow_source_alternatives}
            onChange={(e) =>
              c.policy({ ...p, allow_source_alternatives: e.target.checked })
            }
          />
          {t("previewAllowSourceAlternatives")}
        </label>
        <label>
          <input
            type="checkbox"
            checked={p.replace_compatible_installed}
            onChange={(e) =>
              c.policy({ ...p, replace_compatible_installed: e.target.checked })
            }
          />
          {t("previewReplaceCompatible")}
        </label>
      </div>
    </details>
  );
}
function Environment({ c, profile }: { c: Changes; profile: Profile }) {
  const t = useTranslate(),
    m = c.migration;
  const change = (
    game: string,
    loader: ProfileLoader,
    version: string | null,
  ) => c.setMigration(setMigrationTargetEnvironment(m, game, loader, version));
  const game = m.targetGameVersion.trim(),
    version = m.targetLoaderVersion?.trim() || null;
  const invalid =
    !game ||
    [game, version ?? ""].some(
      (s) => s === "." || s === ".." || /[\\/]/.test(s),
    ) ||
    (game === profile.game_version &&
      m.targetLoader === profile.loader &&
      version === profile.loader_version);
  return (
    <>
      <h3>{t("changes.migrate")}</h3>
      <p>{t("changes.manual")}</p>
      <div className="changes-tools">
        <label>
          Minecraft
          <input
            className="changes-game"
            maxLength={64}
            value={m.targetGameVersion}
            onChange={(e) =>
              change(e.target.value, m.targetLoader, m.targetLoaderVersion)
            }
          />
        </label>
        <label>
          {t("profiles.loader")}
          <select
            value={m.targetLoader}
            onChange={(e) =>
              change(m.targetGameVersion, e.target.value as ProfileLoader, null)
            }
          >
            {loaders.map((l) => (
              <option key={l} value={l}>
                {loaderNames[l]}
              </option>
            ))}
          </select>
        </label>
        {m.targetLoader !== "vanilla" && (
          <label>
            {t("profiles.loaderVersion")}
            <input
              maxLength={64}
              value={m.targetLoaderVersion ?? ""}
              onChange={(e) =>
                change(m.targetGameVersion, m.targetLoader, e.target.value)
              }
            />
          </label>
        )}
      </div>
      <Policy c={c} />
      {invalid && <small>{t("changes.invalid")}</small>}
      <div>
        <button
          className="profile-primary changes-analyze"
          disabled={invalid}
          onClick={() =>
            void c.calculate({
              ...m,
              targetGameVersion: game,
              targetLoaderVersion: version,
            })
          }
        >
          {t("changes.analyze")}
        </button>
      </div>
    </>
  );
}
function Comparison({ data }: { data: ProfileMigrationPreviewDto }) {
  const t = useTranslate(),
    e = data.environment_comparison;
  return (
    <>
      <h3>{t("changes.compare")}</h3>
      <div className="changes-tools">
        <span>
          Minecraft {e.source_game_version} · {loaderNames[e.source_loader]}{" "}
          {e.source_loader_version}
        </span>{" "}
        →{" "}
        <strong>
          Minecraft {e.target_game_version} · {loaderNames[e.target_loader]}{" "}
          {e.target_loader_version}
        </strong>
      </div>
      <Notes codes={data.warnings} />
    </>
  );
}
function Safety({ data }: { data: ProfileMigrationPreviewDto }) {
  const t = useTranslate();
  return (
    <div className="changes-stack">
      <h3>
        {t("changes.safety")} · {t("changes.worlds")}{" "}
        {data.world_safety.world_count}
      </h3>
      <p>{t("changes.backup")}</p>
      <p>{t("migration.world_safety.preserved")}</p>
      <strong className="changes-warning">
        {t("migration.world_safety.not_guaranteed")}
      </strong>
    </div>
  );
}
function Review({
  c,
  data,
  profile,
}: {
  c: Changes;
  data: Preview;
  profile: Profile;
}) {
  const t = useTranslate(),
    locale = useLocale(),
    dialog = useRef<HTMLDialogElement>(null);
  const [consent, agree] = useState(false);
  const { plan, summary } = data,
    estimate = plan.download_estimate;
  const migration = "items" in data ? data : null;
  const disabled = new Set(
    migration?.items
      .filter((i) => i.status === "disabled")
      .map((i) => i.entry_key),
  );
  const partial = plan.status === "partially_resolved";
  const ready = executable(data);
  return (
    <>
      {migration && <Comparison data={migration} />}
      <div className="changes-tools">
        <h3>{t("changes.plan")}</h3>
        <span className="ui-badge">
          {t(
            partial
              ? "previewStatusPartiallyResolved"
              : plan.status === "blocked"
                ? "previewStatusBlocked"
                : "previewStatusFullyResolved",
          )}
        </span>
        <button
          className="profile-primary changes-review"
          disabled={!ready}
          onClick={() => {
            agree(false);
            dialog.current?.showModal();
          }}
        >
          {t(migration ? "changes.safety" : "workspaceApply")}
        </button>
      </div>
      <div className="changes-tools">
        <span>
          {t("changes.new")} · {summary.new_dependencies_count}
        </span>
        <span>
          {t("changes.changed")} · {summary.changed_dependencies_count}
        </span>
        <span>
          {t("previewActionConflict")} · {summary.conflict_count}
        </span>
        <span>
          {t("previewActionRequiresConfirmation")} ·{" "}
          {summary.confirmation_required_count}
        </span>
        <span>
          {t("previewFilesCount")} · {estimate.files} /{" "}
          {formatKnownBytes(estimate.known_bytes, locale)}
        </span>
        {!!estimate.unknown_sizes && (
          <span>
            {t("previewUnknownSizes")} · {estimate.unknown_sizes}
          </span>
        )}
      </div>
      <Notes codes={data.blocked_reasons} />
      {!!plan.rejected_confirmations.length && (
        <strong>{t("previewRejectedConfirmations")}</strong>
      )}
      {plan.datapack_world_required && (
        <p>{t("previewDatapackWorldRequired")}</p>
      )}
      <PlanActions
        actions={plan.actions}
        disabledKeys={disabled}
        roots={plan.actions.flatMap((a) =>
          a.selected_by_user && a.target ? [sourceIdKey(a.target.project)] : [],
        )}
        locale={locale}
        stale={!!c.task || c.locked}
        confirm={(token) =>
          void c.calculate(migration ? c.migration : undefined, token)
        }
      />
      {(plan.issues.length > 0 || plan.compatibility_findings.length > 0) && (
        <details>
          <summary>
            {t("previewIssues")} ·{" "}
            {plan.issues.length + plan.compatibility_findings.length}
          </summary>
          <Notes
            codes={[
              ...new Set(
                plan.issues.map((i) =>
                  [i.code, i.detail].filter(Boolean).join(" · "),
                ),
              ),
            ]}
          />
          <pre>
            {plan.compatibility_findings
              .map((i) =>
                [
                  i.subject,
                  i.state,
                  ...i.reasons.map((r) => r.field + " / " + r.code),
                ].join(" · "),
              )
              .join("\n")}
          </pre>
        </details>
      )}
      {!!plan.alternatives.length && (
        <details>
          <summary>
            {t("previewAlternatives")} · {plan.alternatives.length}
          </summary>
          <ul>
            {plan.alternatives.map((a, i) => (
              <AlternativeRow key={i} alternative={a} />
            ))}
          </ul>
        </details>
      )}
      {!!plan.alternative_search.incomplete.length && (
        <small>{t("previewAlternativeSearchIncomplete")}</small>
      )}
      {migration && (
        <button onClick={() => c.go("files")}>{t("changes.decide")}</button>
      )}
      {migration && <Safety data={migration} />}
      <Dialog
        ref={dialog}
        title={t(migration ? "changes.migrate" : "workspaceApply")}
      >
        <div className="changes-stack">
          <strong>
            {profile.name} · {t("previewActions")} · {plan.actions.length} ·{" "}
            {formatKnownBytes(estimate.known_bytes, locale)}
          </strong>
          {migration && (
            <>
              <Comparison data={migration} />
              <Safety data={migration} />
            </>
          )}
          <pre className="install-review">
            {plan.actions
              .map((a) =>
                [
                  a.installed?.filename ?? "—",
                  a.installed && disabled.has(a.installed.key)
                    ? t("changes.disable")
                    : a.kind === "remove"
                      ? t("changes.remove")
                      : (a.target_filename ?? a.installed?.filename),
                ].join(" → "),
              )
              .join("\n")}
          </pre>
          {partial && (
            <p className="changes-warning">
              {t("previewStatusPartiallyResolved")} · {t("changes.partial")}
            </p>
          )}
          <label>
            <input
              type="checkbox"
              checked={consent}
              onChange={(e) => agree(e.target.checked)}
            />
            {t(migration ? "changes.consent" : "changes.impact")}
          </label>
          <div className="changes-tools">
            <button onClick={() => dialog.current?.close()}>
              {t("local.cancel")}
            </button>
            <button
              className="profile-primary changes-commit"
              disabled={!ready || !consent || c.locked || !!c.task}
              onClick={() => {
                dialog.current?.close();
                void c.apply(data);
              }}
            >
              {t(migration ? "changes.applyMigration" : "workspaceCommit")}
            </button>
          </div>
        </div>
      </Dialog>
    </>
  );
}
function Transaction({ id, revision }: { id: string; revision: string }) {
  const t = useTranslate(),
    { snapshot } = useActivity();
  const [failed, setFailed] = useState(false);
  const tx = snapshot?.installs.find(
    (i) =>
      i.profile_id === id &&
      [
        "preparing",
        "downloading",
        "verifying",
        "backing_up",
        "applying",
        "committing",
        "rolling_back",
      ].includes(i.state),
  );
  return (
    <div role="status" className="changes-stack">
      <progress aria-label={t("activity")} />
      {t(tx ? installPhaseMessageKey(tx.phase) : "workspaceBusy")}
      {tx?.cancellable && (
        <button
          onClick={async () => {
            const result = await cancelProfilePlan(revision);
            setFailed(!result.ok);
            activityStore.refresh();
          }}
        >
          {t("local.cancel")}
        </button>
      )}
      {failed && t("workspaceCancel")}
    </div>
  );
}
function Updates({ c }: { c: Changes }) {
  const t = useTranslate(),
    locale = useLocale(),
    u = c.updates,
    r = u.report;
  return (
    <>
      <div className="changes-tools">
        <button
          className="profile-primary changes-check"
          onClick={() => void c.check()}
        >
          {t("changes.check")}
        </button>
        <button className="changes-migrate" onClick={c.start}>
          {t("changes.migrate")}
        </button>
        {r && c.checked && (
          <small>
            {t("changes.checked")} · {c.checked.toLocaleString(locale)} ·{" "}
            {t(
              r.stale
                ? "changes.stale"
                : !r.complete
                  ? "changes.partial"
                  : "changes.snapshot",
            )}
          </small>
        )}
      </div>
      <Policy c={c} />
      {!r ? (
        <p>{t("changes.start")}</p>
      ) : (
        <>
          <Notes codes={r.warnings} />
          {r.entries.some((e) => e.status === "metadata_unavailable") && (
            <small className="changes-warning">{t("changes.partial")}</small>
          )}
          <div className="changes-tools">
            <strong>
              {r.summary.available_count
                ? t("updates.status.update_available") +
                  " · " +
                  r.summary.available_count
                : t("changes.empty")}
            </strong>
            <button
              className="changes-all"
              disabled={!r.summary.available_count}
              onClick={() => c.editUpdates(selectAllEligibleUpdates(u))}
            >
              {t("changes.select")}
            </button>
            <button
              className="changes-clear"
              disabled={!u.selectedKeys.length}
              onClick={() => c.editUpdates(clearUpdateSelection(u))}
            >
              {t("changes.clear")}
            </button>
            <button
              className="profile-primary changes-preview"
              disabled={!u.selectedKeys.length || r.stale || !r.complete}
              onClick={() => void c.calculate()}
            >
              {t("changes.review")} · {u.selectedKeys.length}
            </button>
          </div>
          {!!r.entries.length && <ChangeFiles entries={r.entries} c={c} />}
        </>
      )}
    </>
  );
}
export function ProfileChanges({
  profile,
  active,
  blocked,
  onApplying,
}: {
  profile: Profile;
  active: boolean;
  blocked: boolean;
  onApplying: (value: boolean) => void;
}) {
  const c = useProfileChanges(profile, active, blocked, onApplying),
    t = useTranslate(),
    locale = useLocale();
  const { step, task, outcome } = c;
  const panel = useRef<HTMLDivElement>(null),
    last = useRef(step);
  useLayoutEffect(() => {
    if (active && last.current !== step) {
      panel.current?.focus();
      panel.current?.scrollIntoView({ block: "start" });
    }
    last.current = step;
  }, [active, step]);
  const data = c.migration.preview;
  return (
    <div
      ref={panel}
      tabIndex={-1}
      className="profile-tab-content changes changes-stack"
    >
      {task?.kind === "apply" ? (
        <Transaction id={profile.id} revision={task.revision} />
      ) : (
        <>
          {c.error && <ErrorState error={c.error} />}
          {active && c.locked && (
            <p role="status">
              {t(
                profile.state === "needs_repair"
                  ? "profiles.repairHint"
                  : "updates.block.profile_busy",
              )}
            </p>
          )}
          {task && (
            <div className="changes-tools" role="status">
              <progress aria-label={t("changes.analyzing")} />
              {t("changes.analyzing")}
              {task.kind === "preview" && (
                <button onClick={c.cancel}>{t("local.cancel")}</button>
              )}
            </div>
          )}
          {step !== "updates" && (
            <div>
              <button disabled={!!task} onClick={c.back}>
                ← {t("changes.back")}
              </button>
            </div>
          )}
          {step === "result" && outcome && (
            <div role="status" className="ui-card changes-stack changes-result">
              {outcome.error ? (
                <ErrorState error={outcome.error} />
              ) : (
                <>
                  <h3>
                    {t(
                      outcome.migration ? "changes.applied" : "changes.updated",
                    )}
                  </h3>
                  {outcome.migration && (
                    <>
                      {outcome.backup ? (
                        <p>
                          {t("changes.verified")} · {outcome.backup.file_count}{" "}
                          ·{" "}
                          {formatKnownBytes(
                            String(outcome.backup.total_bytes),
                            locale,
                          )}{" "}
                          · {outcome.backup.backup_id}
                        </p>
                      ) : (
                        <p>{t("changes.unverified")}</p>
                      )}
                      <p>{t("migration.world_safety.not_guaranteed")}</p>
                    </>
                  )}
                </>
              )}
            </div>
          )}
          <fieldset className="changes-stack" disabled={!!task || c.locked}>
            <div className="changes-stack" hidden={step !== "updates"}>
              <Updates c={c} />
            </div>
            {step === "environment" && <Environment c={c} profile={profile} />}
            {step === "files" && data && (
              <>
                <Comparison data={data} />
                <div className="changes-tools">
                  <h3>
                    {t("changes.decide")} · {data.items.length}
                  </h3>
                  <button onClick={() => c.go("environment")}>
                    {t("profiles.environment")}
                  </button>
                  <button
                    className="profile-primary changes-preview"
                    onClick={() => c.go("plan")}
                  >
                    {t("changes.review")}
                  </button>
                </div>
                <small>{t("changes.metadata")}</small>
                <Notes codes={data.blocked_reasons} />
                <ChangeFiles entries={data.items} c={c} />
              </>
            )}
            {step === "plan" && c.preview && (
              <Review c={c} profile={profile} data={c.preview} />
            )}
          </fieldset>
        </>
      )}
    </div>
  );
}
