//! Rejects stale workspace reads before they can replace persisted state.
//!
//! The transport owns read execution and merging. This policy owns the
//! revision check, commit ordering, and freshness guard used by async follow-up
//! work such as reminder reconciliation.

use crate::workspace_snapshot::WorkspaceSnapshot;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Default)]
pub struct WorkspaceSnapshotAcceptance {
    revision: u64,
    freshness_generation: Arc<AtomicU64>,
}

impl WorkspaceSnapshotAcceptance {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Invalidates reads started before a verified remote mutation.
    pub fn verified_mutation(&mut self) {
        self.revision += 1;
        self.invalidate_freshness();
    }

    /// Captures a guard for async work that must stop after any newer accepted
    /// snapshot or verified mutation.
    pub fn current_guard(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let captured = self.freshness_generation.load(Ordering::Acquire);
        let generation = Arc::clone(&self.freshness_generation);
        move || generation.load(Ordering::Acquire) == captured
    }

    /// Merges and commits a read only when its starting revision is current.
    ///
    /// The merge runs after the stale check. The revision and async freshness
    /// generation advance only after both merge and commit succeed.
    pub fn accept<Error, Merge, Commit>(
        &mut self,
        started_at_revision: u64,
        current: &WorkspaceSnapshot,
        merge: Merge,
        commit: Commit,
    ) -> Result<Option<WorkspaceSnapshot>, Error>
    where
        Merge: FnOnce(&WorkspaceSnapshot) -> Result<WorkspaceSnapshot, Error>,
        Commit: FnOnce(&WorkspaceSnapshot) -> Result<(), Error>,
    {
        if started_at_revision != self.revision {
            return Ok(None);
        }

        let merged = merge(current)?;
        commit(&merged)?;
        self.revision += 1;
        self.invalidate_freshness();
        Ok(Some(merged))
    }

    fn invalidate_freshness(&self) {
        self.freshness_generation.fetch_add(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::WorkspaceSnapshotAcceptance;
    use crate::workspace_snapshot::WorkspaceSnapshot;
    use std::cell::Cell;

    #[test]
    fn current_read_merges_commits_then_advances_revision() {
        let mut acceptance = WorkspaceSnapshotAcceptance::default();
        let current = WorkspaceSnapshot::empty();
        let mut committed = None;
        let candidate = acceptance
            .accept(
                0,
                &current,
                |snapshot| Ok::<_, &'static str>(snapshot.clone()),
                |snapshot| {
                    committed = Some(snapshot.clone());
                    Ok(())
                },
            )
            .unwrap()
            .unwrap();

        assert_eq!(committed, Some(candidate));
        assert_eq!(acceptance.revision(), 1);
    }

    #[test]
    fn stale_read_skips_merge_and_commit() {
        let mut acceptance = WorkspaceSnapshotAcceptance::default();
        acceptance.verified_mutation();
        let current = WorkspaceSnapshot::empty();
        let merge_calls = Cell::new(0);
        let commit_calls = Cell::new(0);

        let result = acceptance
            .accept(
                0,
                &current,
                |snapshot| {
                    merge_calls.set(merge_calls.get() + 1);
                    Ok::<_, &'static str>(snapshot.clone())
                },
                |_| {
                    commit_calls.set(commit_calls.get() + 1);
                    Ok(())
                },
            )
            .unwrap();

        assert!(result.is_none());
        assert_eq!(merge_calls.get(), 0);
        assert_eq!(commit_calls.get(), 0);
        assert_eq!(acceptance.revision(), 1);
    }

    #[test]
    fn verified_mutation_invalidates_existing_guard() {
        let mut acceptance = WorkspaceSnapshotAcceptance::default();
        let guard = acceptance.current_guard();
        assert!(guard());

        acceptance.verified_mutation();

        assert!(!guard());
        assert!(acceptance.current_guard()());
        assert_eq!(acceptance.revision(), 1);
    }

    #[test]
    fn successful_accept_invalidates_prior_async_guard() {
        let mut acceptance = WorkspaceSnapshotAcceptance::default();
        let guard = acceptance.current_guard();
        let current = WorkspaceSnapshot::empty();

        acceptance
            .accept(
                0,
                &current,
                |snapshot| Ok::<_, &'static str>(snapshot.clone()),
                |_| Ok(()),
            )
            .unwrap();

        assert!(!guard());
        assert!(acceptance.current_guard()());
    }

    #[test]
    fn merge_and_commit_errors_leave_revision_and_freshness_unchanged() {
        let mut acceptance = WorkspaceSnapshotAcceptance::default();
        let current = WorkspaceSnapshot::empty();
        let guard = acceptance.current_guard();

        let merge_error = acceptance.accept(
            0,
            &current,
            |_| Err::<WorkspaceSnapshot, _>("merge failed"),
            |_| Ok(()),
        );
        assert_eq!(merge_error, Err("merge failed"));
        assert!(guard());
        assert_eq!(acceptance.revision(), 0);

        let commit_error = acceptance.accept(
            0,
            &current,
            |snapshot| Ok::<_, &'static str>(snapshot.clone()),
            |_| Err("commit failed"),
        );
        assert_eq!(commit_error, Err("commit failed"));
        assert!(guard());
        assert_eq!(acceptance.revision(), 0);
    }
}
