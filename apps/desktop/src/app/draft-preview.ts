import type { DraftRelationshipChoice } from "../shared/ipc/drafts";
import type { Profile } from "../shared/ipc/profiles";
import { reportPreflight } from "./preflight-progress";
import { useCallback, useEffect, useRef, useState } from "react";
import type { AppError } from "../shared/ipc/app-error";
import { sourceIdKey } from "../shared/ipc/catalog";
import type { ProjectId, Source } from "../shared/ipc/catalog";
import {
  onLocalContentChanged,
  watchProfileContent,
} from "../shared/ipc/local-content";
import {
  cancelInstallationPreview,
  previewInstallation,
} from "../shared/ipc/preview";
import type {
  AlternativeDto,
  ChannelPolicy,
  ConfirmationTokenDto,
  ContentKind,
  FileId,
  InstallPlanDto,
  PinMode,
  PreviewLoader,
  PreviewPolicyInput,
  PreviewRequest,
  PreviewSide,
  RelationshipChoiceDto,
  RemovalRequestInput,
} from "../shared/ipc/preview";
import type { VersionId } from "../shared/ipc/project";

export interface DraftSelection {
  pin?: PinMode;
  project: ProjectId;
  version: VersionId;
  file: FileId | null;
  kind: ContentKind | null;
  title: string;
  versionLabel: string;
  filename: string | null;
}

export interface DraftState {
  revision: string;
  profileId: string | null;
  loaderVersion?: string | null;
  gameVersion: string;
  loader: PreviewLoader | "vanilla";
  side: PreviewSide | null;
  datapackWorld: string;
  selections: DraftSelection[];
  policy: PreviewPolicyInput;
  relationshipChoices: DraftRelationshipChoice[];
  removals: RemovalRequestInput[];
  confirmations: ConfirmationTokenDto[];
}

export function defaultDraftPolicy(): PreviewPolicyInput {
  return {
    channels: "release_only",
    allowed_sources: null,
    preferred_source: null,
    allow_source_alternatives: false,
    replace_compatible_installed: false,
  };
}

export function createInitialDraftState(
  overrides?: Partial<DraftState>,
): DraftState {
  return {
    revision: crypto.randomUUID(),
    profileId: null,
    gameVersion: "1.21.1",
    loader: "fabric",
    side: "client",
    datapackWorld: "",
    selections: [],
    policy: defaultDraftPolicy(),
    relationshipChoices: [],
    removals: [],
    confirmations: [],
    ...overrides,
  };
}

export function relationshipChoiceKey(choice: RelationshipChoiceDto): string {
  return JSON.stringify([
    sourceIdKey(choice.origin.project),
    choice.origin.artifact,
    choice.target.project ? sourceIdKey(choice.target.project) : null,
    choice.target.artifact,
    choice.target.filename,
    choice.target.declared_mod_id,
    choice.kind,
    choice.context,
  ]);
}

export function hasPreviewInputs(state: DraftState): boolean {
  return state.selections.length > 0 || state.profileId !== null;
}

export function buildPreviewRequest(state: DraftState): PreviewRequest {
  const world = state.datapackWorld.trim();
  return {
    revision: state.revision,
    profile_id: state.profileId,
    loader_version: state.loaderVersion,
    game_version: state.gameVersion.trim() || "1.21.1",
    loader: state.loader === "vanilla" ? { other: "vanilla" } : state.loader,
    side: state.side,
    datapack_world: world.length > 0 ? world : null,
    roots: state.selections.map((item) => ({
      project: item.project,
      version: item.version,
      file: item.file,
      kind: item.kind,
    })),
    policy: state.policy,
    relationship_choices: state.relationshipChoices.map(
      ({ origin, target, kind, context }) => ({
        origin,
        target,
        kind,
        context,
      }),
    ),
    removals: state.removals,
    confirmations: state.confirmations,
  };
}

/**
 * Pure transition for applying a verified alternative from the Resolver.
 * Always rotates revision and clears confirmations so confirmations never
 * carry across revisions or actions.
 */
export function applyAlternativeToDraft(
  state: DraftState,
  alternative: AlternativeDto,
): DraftState {
  const nextRevision = crypto.randomUUID();
  const change = alternative.change;
  if (change.kind === "replace_root") {
    const fromKey = sourceIdKey(change.from.project);
    let replaced = false;
    const selections = state.selections.map((item) => {
      if (sourceIdKey(item.project) === fromKey) {
        replaced = true;
        return {
          ...item,
          project: change.to.project,
          version: change.to.version,
          file: change.to.file,
          versionLabel: String(change.to.version.id),
          filename: change.to.file?.external_file ?? null,
        };
      }
      return item;
    });
    if (!replaced) {
      selections.push({
        project: change.to.project,
        version: change.to.version,
        file: change.to.file,
        kind: null,
        title: sourceIdKey(change.to.project),
        versionLabel: String(change.to.version.id),
        filename: change.to.file?.external_file ?? null,
      });
    }
    return {
      ...state,
      revision: nextRevision,
      selections,
      confirmations: [],
    };
  }
  if (change.kind === "select_dependency") {
    const targetKey = sourceIdKey(change.to.project);
    const exists = state.selections.some(
      (item) => sourceIdKey(item.project) === targetKey,
    );
    const selections = exists
      ? state.selections.map((item) =>
          sourceIdKey(item.project) === targetKey
            ? {
                ...item,
                version: change.to.version,
                file: change.to.file,
                versionLabel: String(change.to.version.id),
                filename: change.to.file?.external_file ?? null,
              }
            : item,
        )
      : [
          ...state.selections,
          {
            project: change.to.project,
            version: change.to.version,
            file: change.to.file,
            kind: null,
            title: targetKey,
            versionLabel: String(change.to.version.id),
            filename: change.to.file?.external_file ?? null,
          },
        ];
    return {
      ...state,
      revision: nextRevision,
      selections,
      confirmations: [],
    };
  }
  // omit_relationship
  const keyToRemove = relationshipChoiceKey(change.choice);
  return {
    ...state,
    revision: nextRevision,
    relationshipChoices: state.relationshipChoices.filter(
      (entry) => relationshipChoiceKey(entry) !== keyToRemove,
    ),
    confirmations: [],
  };
}

export type PreviewLoadStatus =
  "idle" | "loading" | "ready" | "cancelled" | "error";

export interface DraftPreviewModel {
  draft: DraftState;
  plan: InstallPlanDto | null;
  isPlanStale: boolean;
  status: PreviewLoadStatus;
  recalculating: boolean;
  error: AppError | null;
  addSelection: (item: DraftSelection) => void;
  removeSelection: (projectKey: string) => void;
  clearDraft: () => void;
  targetProfile: (profile?: Profile) => void;
  setGameVersion: (value: string) => void;
  setLoader: (value: PreviewLoader) => void;
  setSide: (value: PreviewSide | null) => void;
  setDatapackWorld: (value: string) => void;
  setChannelPolicy: (value: ChannelPolicy) => void;
  setAllowedSources: (sources: Source[] | null) => void;
  setPreferredSource: (source: Source | null) => void;
  setAllowSourceAlternatives: (value: boolean) => void;
  setReplaceCompatibleInstalled: (value: boolean) => void;
  toggleRelationshipChoice: (choice: DraftRelationshipChoice) => void;
  applyAlternative: (alternative: AlternativeDto) => void;
  confirmAction: (token: ConfirmationTokenDto) => void;
  requestRemoval: (key: string) => void;
  cancelRemoval: (key: string) => void;
  cancelPreview: () => void;
  preflight?: () => void;
  retry: () => void;
}

export function retargetDraft(
  prev: DraftState,
  profile?: Pick<Profile, "game_version" | "loader" | "id" | "loader_version">,
): DraftState {
  return {
    ...prev,
    profileId: profile?.id ?? null,
    gameVersion: profile?.game_version ?? prev.gameVersion,
    loader: profile?.loader ?? prev.loader,
    loaderVersion: profile?.loader_version ?? null,
    datapackWorld: "",
    removals: [],
    relationshipChoices: [],
    confirmations: [],
  };
}

export function withCatalogSelection(
  prev: DraftState,
  item: DraftSelection,
): DraftState {
  const key = sourceIdKey(item.project);
  const existing = prev.selections.findIndex(
    (entry) => sourceIdKey(entry.project) === key,
  );
  const selections =
    existing >= 0
      ? prev.selections.map((entry, i) =>
          i === existing ? { ...item, pin: item.pin ?? entry.pin } : entry,
        )
      : [...prev.selections, item];
  return {
    ...prev,
    selections,
    relationshipChoices: prev.relationshipChoices.filter(
      (c) => sourceIdKey(c.origin.project) !== key,
    ),
    confirmations: [],
  };
}

export function useDraftPreview(
  initial?: Partial<DraftState>,
  suspended = false,
  savedRevision?: string,
) {
  const [draft, setDraft] = useState<DraftState>(() =>
    createInitialDraftState(initial),
  );
  const [plan, setPlan] = useState<InstallPlanDto | null>(null);
  const [status, setStatus] = useState<PreviewLoadStatus>("idle");
  const [recalculating, setRecalculating] = useState(false);
  const [error, setError] = useState<AppError | null>(null);
  const [trigger, setTrigger] = useState(0);

  const preflightRevision = useRef<string | null>(null);
  const seqRef = useRef(0);
  const inFlightRevisionRef = useRef<string | null>(null);

  const cancelInFlight = useCallback(() => {
    const rev = inFlightRevisionRef.current;
    if (rev) {
      inFlightRevisionRef.current = null;
      reportPreflight();
      void cancelInstallationPreview(rev);
    }
  }, []);

  useEffect(() => {
    return () => {
      cancelInFlight();
    };
  }, [cancelInFlight]);

  useEffect(() => {
    const profileId = draft.profileId;
    if (!profileId || suspended) return;
    let disposed = false;
    let unsubscribe: (() => void) | undefined;
    let watchId: string | undefined;
    let generation = 0;
    void (async () => {
      unsubscribe = await onLocalContentChanged((event) => {
        if (
          disposed ||
          event.profile_id !== profileId ||
          event.watch_id !== watchId ||
          event.generation <= generation
        )
          return;
        generation = event.generation;
        seqRef.current += 1;
        cancelInFlight();
        setDraft((current) =>
          current.profileId !== profileId
            ? current
            : {
                ...current,
                revision: crypto.randomUUID(),
                confirmations: [],
              },
        );
      });
      if (disposed) {
        unsubscribe();
        return;
      }
      const result = await watchProfileContent(profileId);
      if (result.ok && result.data) {
        watchId = result.data.watch_id;
        if (disposed) void watchProfileContent(null, watchId);
      }
    })().catch(() => undefined);
    return () => {
      disposed = true;
      unsubscribe?.();
      if (watchId) void watchProfileContent(null, watchId);
    };
  }, [draft.profileId, cancelInFlight, suspended]);

  useEffect(() => {
    if (savedRevision !== undefined && draft.revision !== savedRevision) {
      cancelInFlight();
      seqRef.current++;
      setRecalculating(false);
      return;
    }
    if (suspended || !hasPreviewInputs(draft)) {
      cancelInFlight();
      seqRef.current += 1;
      if (!suspended) setPlan(null);
      setStatus("idle");
      setRecalculating(false);
      setError(null);
      return;
    }

    const request = buildPreviewRequest(draft);
    const seq = ++seqRef.current;
    inFlightRevisionRef.current = request.revision;

    setError(null);
    setRecalculating(true);
    setStatus((current) => (current === "ready" ? "ready" : "loading"));

    const checking = preflightRevision.current === request.revision;
    preflightRevision.current = null;
    reportPreflight();
    void previewInstallation(
      request,
      draft.profileId
        ? draft.selections.map((s) => s.pin ?? "none")
        : undefined,
      checking
        ? {
            active: () =>
              seq === seqRef.current &&
              inFlightRevisionRef.current === request.revision,
            report: reportPreflight,
          }
        : undefined,
    ).then((result) => {
      // Discard late / superseded responses strictly.
      if (seq !== seqRef.current) return;
      reportPreflight();
      inFlightRevisionRef.current = null;
      setRecalculating(false);

      if (result.ok) {
        if (result.data.revision !== request.revision) {
          return;
        }
        setPlan(result.data);
        setStatus("ready");
        setError(null);
      } else if (result.error.code === "PROVIDER_CANCELLED") {
        setStatus("cancelled");
      } else {
        setError(result.error);
        setStatus("error");
      }
    });
  }, [draft, trigger, cancelInFlight, suspended, savedRevision]);

  const mutateWithFreshRevision = useCallback(
    (updater: (prev: DraftState) => DraftState) => {
      setDraft((prev) => ({
        ...updater(prev),
        revision: crypto.randomUUID(),
        confirmations: [],
      }));
    },
    [],
  );

  const restoreDraft = useCallback(
    (state: DraftState) => {
      cancelInFlight();
      seqRef.current++;
      setDraft(state);
      setPlan(null);
      setStatus("idle");
      setError(null);
      setRecalculating(false);
    },
    [cancelInFlight],
  );
  function setPin(key: string, pin: PinMode) {
    mutateWithFreshRevision((prev) => ({
      ...prev,
      selections: prev.selections.map((item) =>
        sourceIdKey(item.project) === key ? { ...item, pin } : item,
      ),
    }));
  }
  const targetProfile = useCallback(
    (profile?: Profile) => {
      mutateWithFreshRevision((prev) => retargetDraft(prev, profile));
    },
    [mutateWithFreshRevision],
  );
  const addSelection = useCallback(
    (item: DraftSelection) => {
      mutateWithFreshRevision((prev) => withCatalogSelection(prev, item));
    },
    [mutateWithFreshRevision],
  );

  const removeSelection = useCallback(
    (projectKey: string) => {
      mutateWithFreshRevision((prev) => ({
        ...prev,
        relationshipChoices: prev.relationshipChoices.filter(
          (c) => sourceIdKey(c.origin.project) !== projectKey,
        ),
        selections: prev.selections.filter(
          (entry) => sourceIdKey(entry.project) !== projectKey,
        ),
      }));
    },
    [mutateWithFreshRevision],
  );

  const clearDraft = useCallback(() => {
    cancelInFlight();
    seqRef.current += 1;
    setDraft((prev) =>
      createInitialDraftState({
        profileId: prev.profileId,
        loaderVersion: prev.loaderVersion,
        gameVersion: prev.gameVersion,
        loader: prev.loader,
        side: prev.side,
        policy: prev.policy,
      }),
    );
    setPlan(null);
    setStatus("idle");
    setRecalculating(false);
    setError(null);
  }, [cancelInFlight]);

  const setGameVersion = useCallback(
    (value: string) => {
      mutateWithFreshRevision((prev) => ({
        ...prev,
        removals: [],
        relationshipChoices: [],
        gameVersion: value,
      }));
    },
    [mutateWithFreshRevision],
  );

  const setLoader = useCallback(
    (value: PreviewLoader) => {
      mutateWithFreshRevision((prev) => ({
        ...prev,
        removals: [],
        relationshipChoices: [],
        loader: value,
      }));
    },
    [mutateWithFreshRevision],
  );

  const setSide = useCallback(
    (value: PreviewSide | null) => {
      mutateWithFreshRevision((prev) => ({
        ...prev,
        removals: [],
        relationshipChoices: [],
        side: value,
      }));
    },
    [mutateWithFreshRevision],
  );

  const setDatapackWorld = useCallback(
    (value: string) => {
      mutateWithFreshRevision((prev) => ({
        ...prev,
        removals: [],
        relationshipChoices: [],
        datapackWorld: value,
      }));
    },
    [mutateWithFreshRevision],
  );

  const setChannelPolicy = useCallback(
    (channels: ChannelPolicy) => {
      mutateWithFreshRevision((prev) => ({
        ...prev,
        policy: { ...prev.policy, channels },
      }));
    },
    [mutateWithFreshRevision],
  );

  const setAllowedSources = useCallback(
    (allowed_sources: Source[] | null) => {
      mutateWithFreshRevision((prev) => ({
        ...prev,
        policy: { ...prev.policy, allowed_sources },
      }));
    },
    [mutateWithFreshRevision],
  );

  const setPreferredSource = useCallback(
    (preferred_source: Source | null) => {
      mutateWithFreshRevision((prev) => ({
        ...prev,
        policy: { ...prev.policy, preferred_source },
      }));
    },
    [mutateWithFreshRevision],
  );

  const setAllowSourceAlternatives = useCallback(
    (allow_source_alternatives: boolean) => {
      mutateWithFreshRevision((prev) => ({
        ...prev,
        policy: { ...prev.policy, allow_source_alternatives },
      }));
    },
    [mutateWithFreshRevision],
  );

  const setReplaceCompatibleInstalled = useCallback(
    (replace_compatible_installed: boolean) => {
      mutateWithFreshRevision((prev) => ({
        ...prev,
        policy: { ...prev.policy, replace_compatible_installed },
      }));
    },
    [mutateWithFreshRevision],
  );

  const toggleRelationshipChoice = useCallback(
    (choice: DraftRelationshipChoice) => {
      const key = relationshipChoiceKey(choice);
      mutateWithFreshRevision((prev) => {
        const exists = prev.relationshipChoices.some(
          (entry) => relationshipChoiceKey(entry) === key,
        );
        return {
          ...prev,
          relationshipChoices: exists
            ? prev.relationshipChoices.filter(
                (entry) => relationshipChoiceKey(entry) !== key,
              )
            : [...prev.relationshipChoices, choice],
        };
      });
    },
    [mutateWithFreshRevision],
  );

  const applyAlternative = useCallback((alternative: AlternativeDto) => {
    setDraft((prev) => applyAlternativeToDraft(prev, alternative));
  }, []);

  const confirmAction = useCallback((token: ConfirmationTokenDto) => {
    setDraft((prev) => {
      // Only attach confirmation if it belongs to the active revision!
      if (token.revision !== prev.revision) {
        return prev;
      }
      const already = prev.confirmations.some(
        (c) => c.action_fingerprint === token.action_fingerprint,
      );
      if (already) return prev;
      return {
        ...prev,
        confirmations: [...prev.confirmations, token],
      };
    });
  }, []);

  const requestRemoval = useCallback(
    (key: string) => {
      mutateWithFreshRevision((prev) => {
        if (prev.removals.some((r) => r.kind === "by_key" && r.key === key)) {
          return prev;
        }
        return {
          ...prev,
          removals: [...prev.removals, { kind: "by_key", key }],
        };
      });
    },
    [mutateWithFreshRevision],
  );

  const cancelRemoval = useCallback(
    (key: string) => {
      mutateWithFreshRevision((prev) => ({
        ...prev,
        removals: prev.removals.filter(
          (r) => !(r.kind === "by_key" && r.key === key),
        ),
      }));
    },
    [mutateWithFreshRevision],
  );

  const cancelPreview = useCallback(() => {
    seqRef.current += 1;
    cancelInFlight();
    setRecalculating(false);
    setStatus("cancelled");
  }, [cancelInFlight]);

  const retry = useCallback(() => {
    setTrigger((n) => n + 1);
  }, []);

  const isPlanStale = plan !== null && plan.revision !== draft.revision;

  return {
    draft,
    plan,
    isPlanStale,
    restoreDraft,
    setPin,
    status,
    recalculating,
    error,
    addSelection,
    removeSelection,
    clearDraft,
    targetProfile,
    setGameVersion,
    setLoader,
    setSide,
    setDatapackWorld,
    setChannelPolicy,
    setAllowedSources,
    setPreferredSource,
    setAllowSourceAlternatives,
    setReplaceCompatibleInstalled,
    toggleRelationshipChoice,
    applyAlternative,
    confirmAction,
    requestRemoval,
    cancelRemoval,
    cancelPreview,
    preflight: () => {
      preflightRevision.current = draft.revision;
      retry();
    },
    retry,
  };
}
