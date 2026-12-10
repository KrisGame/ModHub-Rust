use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use modhub::profiles::ProfileId;
use serde::Serialize;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use uuid::Uuid;

use crate::{
    app_paths::{AppPaths, ContentEnumLimits, DiscoveredContentFile},
    error::{AppError, ErrorCode},
};

const INTERVAL: Duration = Duration::from_millis(500);
const MAX_DEBOUNCE_SAMPLES: usize = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct ContentChange {
    pub(crate) profile_id: ProfileId,
    pub(crate) watch_id: Uuid,
    pub(crate) generation: u64,
    pub(crate) reconciliation_required: bool,
    pub(crate) unavailable: bool,
}

#[derive(Clone, Default)]
pub(crate) struct ProfileWatcher(Arc<Inner>);

#[derive(Default)]
struct Inner {
    active: Mutex<Option<Active>>,
    history: Mutex<WatchHistory>,
    shutdown: CancellationToken,
    tasks: TaskTracker,
    sampler: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct WatchHistory {
    fallback: Option<Uuid>,
    profiles: BTreeMap<ProfileId, (Uuid, u64)>,
}

struct Active {
    status: ContentChange,
    cancel: CancellationToken,
}

#[derive(Eq, PartialEq)]
enum Observation {
    Files(Vec<DiscoveredContentFile>),
    Overflow,
    Unavailable,
}

#[derive(Default)]
struct Debounce {
    previous: Option<Observation>,
    pending: usize,
}

impl Debounce {
    fn observe(&mut self, current: Observation) -> (bool, bool) {
        let changed = self.previous.as_ref() != Some(&current);
        let invalidates =
            changed && (self.previous.is_some() || !matches!(current, Observation::Files(_)));
        self.previous = Some(current);
        if invalidates || self.pending > 0 {
            self.pending += 1;
        }
        let publish = self.pending > 0 && (!changed || self.pending >= MAX_DEBOUNCE_SAMPLES);
        if publish {
            self.pending = 0;
        }
        (invalidates, publish)
    }
}

impl ProfileWatcher {
    pub(crate) fn generation(&self, profile_id: ProfileId) -> Option<(Uuid, u64)> {
        let history = self.0.history.lock().unwrap();
        history
            .profiles
            .get(&profile_id)
            .copied()
            .or_else(|| history.fallback.map(|id| (id, 0)))
    }

    pub(crate) fn start(
        &self,
        paths: AppPaths,
        profile_id: ProfileId,
        emit: impl Fn(ContentChange) + Send + 'static,
    ) -> Result<ContentChange, AppError> {
        let mut active = self.0.active.lock().unwrap();
        if self.0.shutdown.is_cancelled() {
            return Err(AppError::new(
                ErrorCode::ProviderCancelled,
                "watch_profile_content",
            ));
        }
        if let Some(current) = active
            .as_ref()
            .filter(|current| current.status.profile_id == profile_id)
        {
            return Ok(current.status);
        }
        if let Some(previous) = active.take() {
            previous.cancel.cancel();
        }
        let cancel = self.0.shutdown.child_token();
        let status = ContentChange {
            profile_id,
            watch_id: Uuid::new_v4(),
            generation: 0,
            reconciliation_required: false,
            unavailable: false,
        };
        *active = Some(Active {
            status,
            cancel: cancel.clone(),
        });
        let watcher = self.clone();
        tauri::async_runtime::spawn(self.0.tasks.track_future(async move {
            watcher.run(paths, status, cancel, emit).await;
        }));
        Ok(status)
    }

    async fn run(
        &self,
        paths: AppPaths,
        mut status: ContentChange,
        cancel: CancellationToken,
        emit: impl Fn(ContentChange),
    ) {
        let mut debounce = Debounce::default();
        let mut reconciliation_required = false;
        let mut timer = tokio::time::interval(INTERVAL);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if cancel.run_until_cancelled(timer.tick()).await.is_none() {
                break;
            }
            let Some(_slot) = cancel.run_until_cancelled(self.0.sampler.lock()).await else {
                break;
            };
            let sampled_paths = paths.clone();
            let sampled_cancel = cancel.clone();
            let profile_id = status.profile_id;
            let observation = match tauri::async_runtime::spawn_blocking(move || {
                sampled_paths.enumerate_profile_content(
                    profile_id,
                    ContentEnumLimits::default(),
                    &sampled_cancel,
                )
            })
            .await
            {
                Ok(Ok(listing)) if !listing.truncated => Observation::Files(listing.files),
                Ok(Ok(_)) => Observation::Overflow,
                _ => Observation::Unavailable,
            };
            if cancel.is_cancelled() {
                break;
            }
            status.unavailable = matches!(observation, Observation::Unavailable);
            reconciliation_required |= !matches!(observation, Observation::Files(_))
                || debounce
                    .previous
                    .as_ref()
                    .is_some_and(|previous| !matches!(previous, Observation::Files(_)));
            status.reconciliation_required = reconciliation_required;
            let (changed, publish) = debounce.observe(observation);
            if changed {
                status.generation += 1;
                let mut active = self.0.active.lock().unwrap();
                let Some(current) = active
                    .as_mut()
                    .filter(|current| current.status.watch_id == status.watch_id)
                else {
                    break;
                };
                current.status = status;
                let mut history = self.0.history.lock().unwrap();
                if history.profiles.len() >= 128
                    && !history.profiles.contains_key(&status.profile_id)
                {
                    history.profiles.clear();
                    history.fallback = Some(Uuid::new_v4());
                }
                history
                    .profiles
                    .insert(status.profile_id, (status.watch_id, status.generation));
            }
            if publish && !cancel.is_cancelled() {
                // Preserve an overflow/recovery indicator through the debounce window.
                let current = self
                    .0
                    .active
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|current| current.status.watch_id == status.watch_id)
                    .map(|current| current.status);
                if let Some(current) = current {
                    emit(current);
                }
                reconciliation_required = false;
            }
        }
    }

    pub(crate) fn stop(&self) {
        if let Some(active) = self.0.active.lock().unwrap().take() {
            active.cancel.cancel();
        }
    }

    pub(crate) fn stop_watch(&self, watch_id: Uuid) {
        let mut active = self.0.active.lock().unwrap();
        if active
            .as_ref()
            .is_some_and(|current| current.status.watch_id == watch_id)
            && let Some(current) = active.take()
        {
            current.cancel.cancel();
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.0.shutdown.cancel();
        self.stop();
        self.0.tasks.close();
        self.0.tasks.wait().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debounce_coalesces_faults_and_bounds_publication_latency() {
        let mut debounce = Debounce::default();
        assert_eq!(
            debounce.observe(Observation::Files(Vec::new())),
            (false, false)
        );
        assert_eq!(debounce.observe(Observation::Overflow), (true, false));
        assert_eq!(debounce.observe(Observation::Unavailable), (true, false));
        assert_eq!(debounce.observe(Observation::Overflow), (true, false));
        assert_eq!(debounce.observe(Observation::Unavailable), (true, true));
        assert_eq!(
            debounce.observe(Observation::Files(Vec::new())),
            (true, false)
        );
        assert_eq!(
            debounce.observe(Observation::Files(Vec::new())),
            (false, true)
        );
    }

    #[test]
    fn external_rename_and_removal_invalidate_only_the_selected_profile() {
        use modhub::profiles::ProfileId;
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(root.path()).unwrap();
        tauri::async_runtime::block_on(async {
            let profile_id = ProfileId::from_uuid(Uuid::new_v4()).unwrap();
            let other = ProfileId::from_uuid(Uuid::new_v4()).unwrap();
            let dirs = paths.prepare_profile_dirs(profile_id).unwrap();
            let first = dirs.game.join("mods/a.jar");
            let second = dirs.game.join("mods/b.jar");
            std::fs::write(&first, b"original").unwrap();
            let watcher = ProfileWatcher::default();
            let (events, mut receive) = tokio::sync::mpsc::channel(8);
            let started = watcher
                .start(paths.clone(), profile_id, move |event| {
                    let _ = events.try_send(event);
                })
                .unwrap();
            tokio::time::sleep(INTERVAL + INTERVAL).await;
            std::fs::rename(&first, &second).unwrap();
            let renamed = tokio::time::timeout(Duration::from_secs(4), receive.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(renamed.watch_id, started.watch_id);
            assert_eq!(watcher.generation(other), None);
            std::fs::remove_file(second).unwrap();
            let removed = tokio::time::timeout(Duration::from_secs(4), receive.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(removed.generation > renamed.generation);
            watcher.shutdown().await;
            assert_eq!(
                watcher.generation(profile_id),
                Some((started.watch_id, removed.generation))
            );
        });
    }
}
