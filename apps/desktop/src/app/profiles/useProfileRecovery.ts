import { listenActivityEvent } from "../../shared/ipc/activity-events";
import { useEffect, useRef, useState } from "react";
import { isRecord } from "../../shared/ipc/app-error";
import {
  isProfileRecoveryView,
  RECOVERY_CHANGED_EVENT,
  toProfileCardRecoveryState,
} from "../../shared/ipc/install";
import type { ProfileCardRecoveryState } from "../../shared/ipc/install";

export function useProfileRecovery(refresh: () => void) {
  const [profiles, setProfiles] = useState<
    ReadonlyMap<string, ProfileCardRecoveryState>
  >(() => new Map());
  const observed = useRef(
    new Map<string, { sequence: number; terminal?: string }>(),
  );

  useEffect(() => {
    let closed = false;
    let timer: number | undefined;
    const subscription = listenActivityEvent(
      RECOVERY_CHANGED_EVENT,
      (payload) => {
        if (
          closed ||
          !isRecord(payload) ||
          payload.schema_version !== 1 ||
          typeof payload.sequence !== "number" ||
          !Number.isSafeInteger(payload.sequence) ||
          !isProfileRecoveryView(payload.profile)
        )
          return;

        const profile = payload.profile;
        const view = toProfileCardRecoveryState(profile);
        const previous = observed.current.get(view.profileId);
        if (previous && payload.sequence <= previous.sequence) return;
        const terminal =
          view.status === "recovered" || view.status === "needs_repair";
        const signature = terminal
          ? JSON.stringify([
              profile.status,
              profile.profile_state,
              profile.transaction_id,
              profile.outcome,
            ])
          : previous?.terminal;
        observed.current.set(view.profileId, {
          sequence: payload.sequence,
          terminal: signature,
        });
        setProfiles((previous) => {
          const updated = new Map(previous);
          if (!view.isLocked) updated.delete(view.profileId);
          else updated.set(view.profileId, view);
          return updated;
        });
        // Reading a damaged profile may repeat the same recovery result.
        if (terminal && signature !== previous?.terminal) {
          window.clearTimeout(timer);
          timer = window.setTimeout(refresh, 150);
        }
      },
    );
    void subscription.catch(() => undefined);
    return () => {
      closed = true;
      window.clearTimeout(timer);
      void subscription.then((unlisten) => unlisten()).catch(() => undefined);
    };
  }, [refresh]);

  return profiles;
}
