//! Coordination locks for concurrent operations on spaces, checkpoints, jobs,
//! per-project quota admission, and the state file.
//!
//! Long-running operations acquire the space lock first, then an optional job
//! or target checkpoint lock when one is involved, then the per-project
//! admission lock when checking/committing quota-bound state, then the state
//! lock and database; garbage collection and checkpoint removal start with one
//! checkpoint lock. Job-only monitor paths use job, state, database. This fixed
//! order prevents deadlocks between connections. The state lock is held only
//! across `State::load`, the in-memory change, and `State::store`, never across
//! a btrfs or VM operation. Poisoning is recovered with `into_inner`: these
//! locks serialize state-file access rather than guard an in-memory invariant,
//! so continuing after a panicking connection is safe. Entries whose only owner
//! is the registry are swept when another resource lock is acquired, so
//! abandoned ids do not remain in the maps.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

pub struct Registry {
    state: Mutex<()>,
    spaces: Mutex<HashMap<Uuid, Arc<Mutex<()>>>>,
    checkpoints: Mutex<HashMap<Uuid, Arc<Mutex<()>>>>,
    jobs: Mutex<HashMap<Uuid, Arc<Mutex<()>>>>,
    projects: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    starting: Arc<Mutex<HashMap<String, HashSet<Uuid>>>>,
    pub storage: crate::quota::StorageAccounting,
}

/// Releases an in-flight running-VM admission reservation when VM startup
/// finishes (or fails) so the slot hands off cleanly to `/proc` detection.
pub struct RunningSlotGuard {
    starting: Arc<Mutex<HashMap<String, HashSet<Uuid>>>>,
    project: String,
    space_id: Uuid,
}

impl Drop for RunningSlotGuard {
    fn drop(&mut self) {
        let mut starting = self
            .starting
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(spaces) = starting.get_mut(&self.project) {
            spaces.remove(&self.space_id);
            if spaces.is_empty() {
                starting.remove(&self.project);
            }
        }
    }
}

impl Registry {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(()),
            spaces: Mutex::new(HashMap::new()),
            checkpoints: Mutex::new(HashMap::new()),
            jobs: Mutex::new(HashMap::new()),
            projects: Mutex::new(HashMap::new()),
            starting: Arc::new(Mutex::new(HashMap::new())),
            storage: crate::quota::StorageAccounting::default(),
        }
    }

    pub fn space_lock(&self, id: Uuid) -> Arc<Mutex<()>> {
        let mut spaces = self
            .spaces
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        spaces.retain(|_, lock| Arc::strong_count(lock) > 1);
        spaces
            .entry(id)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Serializes operations that read or remove one checkpoint's files.
    ///
    /// Entries with no external `Arc` owner are evicted on the next acquire,
    /// matching [`Self::space_lock`] so the registry does not grow with every
    /// short-lived checkpoint id.
    pub fn checkpoint_lock(&self, id: Uuid) -> Arc<Mutex<()>> {
        let mut checkpoints = self
            .checkpoints
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        checkpoints.retain(|_, lock| Arc::strong_count(lock) > 1);
        checkpoints
            .entry(id)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }
    /// Serializes operations that monitor, cancel, or reconcile one job.
    ///
    /// Job-only paths acquire this lock before the state and database locks;
    /// space lifecycle paths query active rows directly and never acquire it.
    pub fn job_lock(&self, id: Uuid) -> Arc<Mutex<()>> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|error| error.into_inner());
        jobs.retain(|_, lock| Arc::strong_count(lock) > 1);
        jobs.entry(id)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Serializes quota admission probes and state commits for one project.
    ///
    /// Acquired after any space and checkpoint lock, and before `state_lock`
    /// and the database lock, so slow `btrfs` or `/proc` probes in one project
    /// never block unrelated projects. Idle entries are evicted on the next
    /// acquire, matching [`Self::space_lock`] and [`Self::checkpoint_lock`].
    pub fn project_lock(&self, project: &str) -> Arc<Mutex<()>> {
        let mut projects = self
            .projects
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        projects.retain(|_, lock| Arc::strong_count(lock) > 1);
        projects
            .entry(project.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Returns space IDs in `project` that have an active start-slot
    /// reservation while their VM is booting.
    pub fn reserved_running_ids(&self, project: &str) -> HashSet<Uuid> {
        self.starting
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(project)
            .cloned()
            .unwrap_or_default()
    }

    /// Reserves a running-VM slot for `space_id` in `project` until the
    /// returned guard is dropped.
    pub fn reserve_running_slot(&self, project: &str, space_id: Uuid) -> RunningSlotGuard {
        self.starting
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(project.to_owned())
            .or_default()
            .insert(space_id);
        RunningSlotGuard {
            starting: Arc::clone(&self.starting),
            project: project.to_owned(),
            space_id,
        }
    }

    pub fn state_lock(&self) -> &Mutex<()> {
        &self.state
    }

    #[cfg(test)]
    fn space_lock_count(&self) -> usize {
        self.spaces
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }

    #[cfg(test)]
    fn checkpoint_lock_count(&self) -> usize {
        self.checkpoints
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }

    #[cfg(test)]
    fn job_lock_count(&self) -> usize {
        self.jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }

    #[cfg(test)]
    fn project_lock_count(&self) -> usize {
        self.projects
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }

    #[cfg(test)]
    fn starting_project_count(&self) -> usize {
        self.starting
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicBool, Ordering},
    };
    use std::thread;

    #[test]
    fn released_space_locks_are_evicted_on_next_acquire() {
        let registry = Registry::new();

        for _ in 0..1_000 {
            let space_lock = registry.space_lock(Uuid::new_v4());
            let _space_guard = space_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }

        let count = registry.space_lock_count();
        assert!(count <= 1, "space lock map grew to {count} entries");
    }

    #[test]
    fn released_checkpoint_locks_are_evicted_on_next_acquire() {
        let registry = Registry::new();

        for _ in 0..1_000 {
            let checkpoint_lock = registry.checkpoint_lock(Uuid::new_v4());
            let _checkpoint_guard = checkpoint_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }

        let count = registry.checkpoint_lock_count();
        assert!(count <= 1, "checkpoint lock map grew to {count} entries");
    }

    #[test]
    fn checkpoint_lock_blocks_same_id_until_consumer_finishes() {
        let registry = Arc::new(Registry::new());
        let id = Uuid::new_v4();
        let checkpoint_lock = registry.checkpoint_lock(id);
        let checkpoint_guard = checkpoint_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let attempted = Arc::new(Barrier::new(2));
        let entered = Arc::new(Barrier::new(2));
        let acquired = Arc::new(AtomicBool::new(false));
        let worker_lock = Arc::clone(&checkpoint_lock);
        let worker_attempted = Arc::clone(&attempted);
        let worker_entered = Arc::clone(&entered);
        let worker_acquired = Arc::clone(&acquired);
        let worker = thread::spawn(move || {
            worker_attempted.wait();
            let _guard = worker_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            worker_acquired.store(true, Ordering::Release);
            worker_entered.wait();
        });
        attempted.wait();
        assert!(!acquired.load(Ordering::Acquire));
        drop(checkpoint_guard);
        entered.wait();
        worker.join().expect("checkpoint consumer thread");
    }

    #[test]
    fn released_job_locks_are_evicted_on_next_acquire() {
        let registry = Registry::new();

        for _ in 0..1_000 {
            let job_lock = registry.job_lock(Uuid::new_v4());
            let _job_guard = job_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }

        let count = registry.job_lock_count();
        assert!(count <= 1, "job lock map grew to {count} entries");
    }

    #[test]
    fn job_lock_blocks_same_id_until_consumer_finishes() {
        let registry = Arc::new(Registry::new());
        let id = Uuid::new_v4();
        let job_lock = registry.job_lock(id);
        let job_guard = job_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let attempted = Arc::new(Barrier::new(2));
        let entered = Arc::new(Barrier::new(2));
        let acquired = Arc::new(AtomicBool::new(false));
        let worker_lock = Arc::clone(&job_lock);
        let worker_attempted = Arc::clone(&attempted);
        let worker_entered = Arc::clone(&entered);
        let worker_acquired = Arc::clone(&acquired);
        let worker = thread::spawn(move || {
            worker_attempted.wait();
            let _guard = worker_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            worker_acquired.store(true, Ordering::Release);
            worker_entered.wait();
        });
        attempted.wait();
        assert!(!acquired.load(Ordering::Acquire));
        drop(job_guard);
        entered.wait();
        worker.join().expect("job consumer thread");
    }

    #[test]
    fn released_project_locks_are_evicted_on_next_acquire() {
        let registry = Registry::new();

        for i in 0..1_000 {
            let project_lock = registry.project_lock(&format!("project-{i}"));
            let _project_guard = project_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }

        let count = registry.project_lock_count();
        assert!(count <= 1, "project lock map grew to {count} entries");
    }

    #[test]
    fn project_lock_blocks_same_project_until_consumer_finishes() {
        let registry = Arc::new(Registry::new());
        let project_lock = registry.project_lock("project-a");
        let project_guard = project_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let attempted = Arc::new(Barrier::new(2));
        let entered = Arc::new(Barrier::new(2));
        let acquired = Arc::new(AtomicBool::new(false));
        let worker_lock = Arc::clone(&project_lock);
        let worker_attempted = Arc::clone(&attempted);
        let worker_entered = Arc::clone(&entered);
        let worker_acquired = Arc::clone(&acquired);
        let worker = thread::spawn(move || {
            worker_attempted.wait();
            let _guard = worker_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            worker_acquired.store(true, Ordering::Release);
            worker_entered.wait();
        });
        attempted.wait();
        assert!(!acquired.load(Ordering::Acquire));
        drop(project_guard);
        entered.wait();
        worker.join().expect("project consumer thread");
    }

    #[test]
    fn running_slot_reservation_releases_and_prunes_on_drop() {
        let registry = Registry::new();
        let space_a = Uuid::new_v4();
        let space_b = Uuid::new_v4();

        let guard_a = registry.reserve_running_slot("project-a", space_a);
        let guard_b = registry.reserve_running_slot("project-a", space_b);
        let reserved = registry.reserved_running_ids("project-a");
        assert!(reserved.contains(&space_a));
        assert!(reserved.contains(&space_b));
        assert_eq!(registry.starting_project_count(), 1);

        drop(guard_a);
        let reserved = registry.reserved_running_ids("project-a");
        assert!(!reserved.contains(&space_a));
        assert!(reserved.contains(&space_b));
        assert_eq!(registry.starting_project_count(), 1);

        drop(guard_b);
        assert_eq!(registry.reserved_running_ids("project-a").len(), 0);
        assert_eq!(registry.starting_project_count(), 0);
    }
}
