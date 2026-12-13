import { useLayoutEffect, useRef, useState } from "react";
import { sourceIdKey } from "../../shared/ipc/catalog";
import { createAppError, type AppError } from "../../shared/ipc/app-error";
import type { Profile } from "../../shared/ipc/profiles";
import type {
  ConfirmationTokenDto,
  PreviewPolicyInput,
} from "../../shared/ipc/preview";
import {
  applyProfileMigration,
  applyProfileUpdates,
  cancelProfilePlan,
  checkProfileUpdates,
  listProfileBackups,
  planProfileUpdates,
  previewProfileMigration,
  type ProfileBackupSummary,
  type ProfileMigrationPreviewDto,
  type UpdatePlanPreviewDto,
  type InstallTransactionView,
} from "../../shared/ipc/updates";
import {
  applyUpdateCheckReport,
  buildApplyRequest,
  buildMigrationPreviewRequest,
  buildUpdatePlanRequest,
  createMigrationPreviewState,
  createUpdateListState,
  type MigrationPreviewState,
  type UpdateListState,
} from "../profile-updates";
import { activityStore } from "../activity-store";

export type Preview = ProfileMigrationPreviewDto | UpdatePlanPreviewDto;
export function belongsTo(
  preview: Preview,
  profile: Pick<Profile, "id" | "revision">,
  revision: string,
) {
  const { plan } = preview;
  return (
    preview.profile_id === profile.id &&
    preview.profile_revision === profile.revision &&
    preview.revision === revision &&
    plan.revision === revision &&
    plan.freshness.revision === revision &&
    plan.freshness.profile_revision === profile.revision &&
    preview.snapshot_fingerprint === plan.freshness.snapshot_fingerprint &&
    (!("check" in preview) ||
      (preview.check.profile_id === profile.id &&
        preview.check.profile_revision === profile.revision))
  );
}
export function executable(preview: Preview) {
  const { plan } = preview;
  return (
    preview.can_apply &&
    !preview.blocked_reasons.length &&
    plan.status !== "blocked" &&
    !plan.rejected_confirmations.length &&
    (!plan.datapack_world_required || !!plan.datapack_world) &&
    !plan.profile_snapshot?.stale &&
    plan.profile_snapshot?.complete === true &&
    (!("check" in preview) ||
      (!preview.check.stale && preview.check.complete)) &&
    plan.actions.every(
      (a) =>
        ![
          "requires_confirmation",
          "conflict",
          "manual",
          "unavailable",
        ].includes(a.kind) &&
        (!a.confirmation || a.confirmed),
    )
  );
}
export function committed(
  view: Pick<
    InstallTransactionView,
    "profile_id" | "source_revision" | "state" | "phase" | "commit_stage"
  >,
  p: Preview,
) {
  return (
    view.profile_id === p.profile_id &&
    view.source_revision === p.profile_revision &&
    view.phase === "completed" &&
    view.state === "completed" &&
    view.commit_stage === "finalized"
  );
}
function initial(profile: Profile) {
  return createMigrationPreviewState(
    profile.id,
    profile.game_version,
    profile.loader,
    profile.loader_version,
  );
}
type Step = "updates" | "environment" | "files" | "plan" | "result";
export function sameSelection(
  state: UpdateListState,
  preview: UpdatePlanPreviewDto,
) {
  const report = state.report;
  if (
    !report ||
    !state.selectedKeys.length ||
    report.snapshot_fingerprint !== preview.check.snapshot_fingerprint
  )
    return false;
  const before = new Map(report.entries.map((e) => [e.entry_key, e.candidate]));
  const after = new Map(preview.check.entries.map((e) => [e.entry_key, e]));
  return state.selectedKeys.every((key) => {
    const prior = before.get(key),
      entry = after.get(key),
      current = entry?.candidate;
    return (
      prior &&
      current &&
      entry.auto_selectable &&
      entry.status === "update_available" &&
      sourceIdKey(prior.candidate_project) ===
        sourceIdKey(current.candidate_project) &&
      sourceIdKey(prior.candidate_version_id) ===
        sourceIdKey(current.candidate_version_id) &&
      prior.candidate_file_id.external_file ===
        current.candidate_file_id.external_file
    );
  });
}
type Task = { kind: "check" | "preview" | "apply"; revision: string };
type Outcome = {
  migration: boolean;
  backup?: ProfileBackupSummary;
  error?: AppError;
};
export function useProfileChanges(
  profile: Profile,
  active: boolean,
  blocked: boolean,
  onApplying: (value: boolean) => void,
) {
  const [step, go] = useState<Step>("updates");
  const [updates, setUpdates] = useState(() =>
    createUpdateListState(profile.id),
  );
  const [migration, setMigration] = useState(() => initial(profile));
  const [checked, setChecked] = useState<Date>();
  const [world, setWorld] = useState("");
  const [error, setError] = useState<AppError>();
  const [outcome, setOutcome] = useState<Outcome>();
  const [task, setTask] = useState<Task>();
  const sequence = useRef(0);
  const running = useRef<Task | undefined>(undefined);
  const previous = useRef(profile.revision);

  const preview = migration.preview ?? updates.planPreview;
  const locked =
    blocked || !active || !["draft", "ready"].includes(profile.state);
  function begin(next: Task) {
    if (running.current || locked) return false;
    sequence.current++;
    running.current = next;
    setTask(next);
    setError(undefined);
    return true;
  }
  function finish(next: Task) {
    if (running.current !== next) return false;
    running.current = undefined;
    setTask(undefined);
    return true;
  }
  function invalidate() {
    setUpdates((s) => ({ ...s, confirmations: [], planPreview: null }));
    setMigration((s) => ({ ...s, confirmations: [], preview: null }));
  }
  useLayoutEffect(() => {
    if (previous.current !== profile.revision) {
      previous.current = profile.revision;
      setMigration(initial(profile));
      setWorld("");
      setUpdates((s) =>
        s.report?.profile_revision === profile.revision
          ? s
          : createUpdateListState(profile.id, s.policy),
      );
      go((s) => (s === "result" ? s : "updates"));
    }
    if (running.current?.kind !== "apply") setTask(undefined);
    if (!active || blocked) {
      if (blocked)
        setUpdates((s) =>
          s.report ? { ...s, report: { ...s.report, stale: true } } : s,
        );
      invalidate();
      go((s) => (s === "plan" || s === "files" ? "updates" : s));
    }
    return () => {
      const pending = running.current;
      if (pending?.kind === "preview") void cancelProfilePlan(pending.revision);
      if (pending?.kind !== "apply") running.current = undefined;
    };
  }, [active, blocked, profile.id, profile.revision]);
  function editUpdates(s: UpdateListState) {
    setError(undefined);
    setUpdates(s);
    setMigration(initial(profile));
  }
  function policy(value: PreviewPolicyInput) {
    sequence.current++;
    editUpdates(createUpdateListState(profile.id, value));
    setChecked(undefined);
    setMigration({
      ...migration,
      policy: value,
      confirmations: [],
      decisions: {},
      preview: null,
    });
  }
  async function check() {
    const next: Task = { kind: "check", revision: crypto.randomUUID() };
    if (!begin(next)) return;
    invalidate();
    setUpdates(createUpdateListState(profile.id, updates.policy));
    setChecked(undefined);
    const result = await checkProfileUpdates({
      profile_id: profile.id,
      policy: updates.policy,
    });
    if (!finish(next)) return;
    if (!result.ok) return setError(result.error);
    if (
      result.data.profile_id !== profile.id ||
      result.data.profile_revision !== profile.revision
    ) {
      setError(createAppError("PLAN_STALE"));
      window.dispatchEvent(new Event("modhub:installation-settled"));
      return;
    }
    setChecked(new Date());
    setUpdates(applyUpdateCheckReport(updates, result.data));
  }
  async function calculate(
    target?: MigrationPreviewState,
    token?: ConfirmationTokenDto,
  ) {
    if (!target && !updates.selectedKeys.length) return;
    if (
      token &&
      (!preview ||
        token.revision !== preview.revision ||
        token.profile_revision !== profile.revision ||
        token.snapshot_fingerprint !== preview.snapshot_fingerprint ||
        !preview.plan.actions.some(
          (a) => !a.confirmed && a.confirmation?.token === token,
        ))
    )
      return;
    const revision = token?.revision ?? crypto.randomUUID();
    const next: Task = { kind: "preview", revision };
    if (!begin(next)) return;
    const confirmations = token
      ? [...(target ?? updates).confirmations, token]
      : [];
    const options = {
      revision,
      confirmations,
      datapack_world: world.trim() || null,
    };
    const result = target
      ? await previewProfileMigration({
          ...buildMigrationPreviewRequest(target),
          ...options,
        })
      : await planProfileUpdates({
          ...buildUpdatePlanRequest(updates),
          ...options,
        });
    if (!finish(next)) return;
    if (!result.ok) {
      setError(result.error);
      invalidate();
      go(target ? "environment" : "updates");
      return;
    }
    const data = result.data;
    if (
      !belongsTo(data, profile, revision) ||
      (token && token.snapshot_fingerprint !== data.snapshot_fingerprint) ||
      ("check" in data && !sameSelection(updates, data))
    ) {
      if (!target)
        setUpdates((s) => ({
          ...s,
          report: s.report ? { ...s.report, stale: true } : null,
        }));
      invalidate();
      setError(createAppError("PLAN_STALE"));
      go(target ? "environment" : "updates");
      return;
    }
    if ("items" in data && target) {
      setMigration({ ...target, confirmations, preview: data });
      go(token ? "plan" : "files");
    } else if ("check" in data) {
      setUpdates({
        ...updates,
        report: data.check,
        confirmations,
        planPreview: data,
      });
      go("plan");
    }
  }
  async function apply(accepted: Preview) {
    if (
      accepted !== preview ||
      step !== "plan" ||
      !belongsTo(accepted, profile, accepted.revision) ||
      !executable(accepted)
    )
      return;
    const next: Task = { kind: "apply", revision: accepted.revision };
    if (!begin(next)) return;
    onApplying(true);
    invalidate();
    setOutcome(undefined);
    const migrating = "items" in accepted;
    const request = buildApplyRequest(accepted);
    const result = await (
      migrating ? applyProfileMigration : applyProfileUpdates
    )(request);
    activityStore.refresh();
    const success = result.ok && committed(result.data, accepted);
    const history =
      success && migrating ? await listProfileBackups(profile.id) : null;
    const backup = history?.ok
      ? history.data.find(
          (b) =>
            result.ok &&
            b.transaction_id === result.data.transaction_id &&
            b.reason === "profile_migration" &&
            b.profile_id === profile.id &&
            b.profile_revision === profile.revision &&
            migrating &&
            b.target_game_version ===
              accepted.environment_comparison.target_game_version &&
            b.target_loader === accepted.environment_comparison.target_loader &&
            b.target_loader_version ===
              accepted.environment_comparison.target_loader_version,
        )
      : undefined;
    if (finish(next)) {
      setOutcome({
        migration: migrating,
        backup,
        error: !result.ok
          ? result.error
          : success
            ? undefined
            : createAppError("UI_FAILURE"),
      });
      go("result");
      setUpdates(createUpdateListState(profile.id, updates.policy));
      setChecked(undefined);
      onApplying(false);
    }
    window.dispatchEvent(new Event("modhub:installation-settled"));
    if (success) {
      const generation = sequence.current;
      const refreshed = await checkProfileUpdates({
        profile_id: profile.id,
        policy: updates.policy,
      });
      if (
        generation !== sequence.current ||
        running.current ||
        (previous.current !== profile.revision &&
          previous.current !== result.data.target_revision)
      )
        return;
      if (!refreshed.ok) {
        setError(refreshed.error);
        return;
      }
      if (
        refreshed.data.profile_id === profile.id &&
        refreshed.data.profile_revision === result.data.target_revision
      ) {
        setUpdates((s) =>
          s.policy === updates.policy && !s.report
            ? applyUpdateCheckReport(s, refreshed.data)
            : s,
        );
        setChecked(new Date());
      }
    }
  }
  return {
    step,
    go,
    updates,
    editUpdates,
    migration,
    setMigration,
    checked,
    check,
    calculate,
    apply,
    preview,
    error,
    outcome,
    task,
    locked,
    world,
    setWorld,
    policy,
    cancel: () => {
      if (task?.kind === "preview" && finish(task))
        void cancelProfilePlan(task.revision);
    },
    back: () => {
      invalidate();
      setError(undefined);
      go("updates");
    },
    start: () => {
      invalidate();
      setMigration({ ...initial(profile), policy: updates.policy });
      setError(undefined);
      go("environment");
    },
  };
}
export type Changes = ReturnType<typeof useProfileChanges>;
