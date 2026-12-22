//! Refresh request coalescing and stale-result policy.
//!
//! This module contains no transport or persistence code. It mirrors the
//! request coordination rules in `RefreshCoordinator.swift` so callers can
//! decide which reads remain required after a refresh completes.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use std::collections::BTreeSet;

/// A half-open instant range displayed in an IANA timezone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefreshRange {
    pub start: DateTime<Utc>,
    pub end_exclusive: DateTime<Utc>,
    pub time_zone: Tz,
}

impl RefreshRange {
    pub fn new(start: DateTime<Utc>, end_exclusive: DateTime<Utc>, time_zone: Tz) -> Option<Self> {
        (start < end_exclusive).then_some(Self {
            start,
            end_exclusive,
            time_zone,
        })
    }

    pub fn covers(&self, requested: &Self) -> bool {
        self.time_zone == requested.time_zone
            && self.start <= requested.start
            && self.end_exclusive >= requested.end_exclusive
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceRefreshScope {
    Full,
    CalendarRange,
    Tasks,
    Targeted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceRefreshPurpose {
    Foreground,
    Revalidation,
    Prefetch,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceRefreshQuery {
    pub range: RefreshRange,
    pub scope: WorkspaceRefreshScope,
    pub request_id: Option<u64>,
    pub task_list_ids: BTreeSet<String>,
    pub calendar_ids: BTreeSet<String>,
    pub refresh_task_lists: bool,
    pub purpose: WorkspaceRefreshPurpose,
}

impl WorkspaceRefreshQuery {
    pub fn new(range: RefreshRange, scope: WorkspaceRefreshScope) -> Self {
        Self {
            range,
            scope,
            request_id: None,
            task_list_ids: BTreeSet::new(),
            calendar_ids: BTreeSet::new(),
            refresh_task_lists: false,
            purpose: WorkspaceRefreshPurpose::Foreground,
        }
    }

    /// Builds the narrowest request which can safely satisfy the requested
    /// calendar and task reads. Existing calendar coverage is reusable only
    /// when it covers the requested interval in the same timezone.
    pub fn targeted(
        range: RefreshRange,
        coverage: Option<&RefreshRange>,
        task_list_ids: BTreeSet<String>,
        calendar_ids: BTreeSet<String>,
        request_id: u64,
    ) -> Self {
        if !calendar_ids.is_empty() {
            if let Some(coverage) = coverage.filter(|coverage| coverage.covers(&range)) {
                let mut query = Self::new(coverage.clone(), WorkspaceRefreshScope::Targeted);
                query.request_id = Some(request_id);
                query.task_list_ids = task_list_ids;
                query.calendar_ids = calendar_ids;
                return query;
            }

            let mut query = Self::new(range, WorkspaceRefreshScope::CalendarRange);
            query.request_id = Some(request_id);
            query.task_list_ids = task_list_ids;
            query.calendar_ids = calendar_ids;
            return query;
        }

        let mut query = Self::new(range, WorkspaceRefreshScope::Targeted);
        query.request_id = Some(request_id);
        query.task_list_ids = task_list_ids;
        query
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefreshTicket<K> {
    pub generation: u64,
    pub key: K,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RefreshFinish<K> {
    Accepted,
    Superseded(RefreshTicket<K>),
    Ignored,
}

/// A small latest-wins coordinator for work whose requests do not accumulate
/// domain requirements.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LatestWinsRefreshCoordinator<K> {
    active: Option<RefreshTicket<K>>,
    pending: Option<K>,
    next_generation: u64,
}

impl<K> Default for LatestWinsRefreshCoordinator<K> {
    fn default() -> Self {
        Self {
            active: None,
            pending: None,
            next_generation: 0,
        }
    }
}

impl<K: Clone + Eq> LatestWinsRefreshCoordinator<K> {
    pub fn active(&self) -> Option<&RefreshTicket<K>> {
        self.active.as_ref()
    }

    pub fn request(&mut self, key: K) -> Option<RefreshTicket<K>> {
        if let Some(active) = self.active.as_ref() {
            self.pending = (active.key != key).then_some(key);
            return None;
        }
        Some(self.start(key))
    }

    pub fn finish(&mut self, ticket: &RefreshTicket<K>) -> RefreshFinish<K> {
        if self.active.as_ref() != Some(ticket) {
            return RefreshFinish::Ignored;
        }
        let Some(pending) = self.pending.take() else {
            self.active = None;
            return RefreshFinish::Accepted;
        };
        RefreshFinish::Superseded(self.start(pending))
    }

    fn start(&mut self, key: K) -> RefreshTicket<K> {
        self.next_generation += 1;
        let ticket = RefreshTicket {
            generation: self.next_generation,
            key,
        };
        self.active = Some(ticket.clone());
        ticket
    }
}

/// The domain facts reported by an accepted transport read.
///
/// `task_lists_loaded` distinguishes a requested task-list refresh from a read
/// which did not request that structure. The IDs are the collections fully
/// read for this range/query, as in `GWSWorkspaceReadResult`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefreshReadSummary {
    pub range: RefreshRange,
    pub complete_calendar: bool,
    pub complete_tasks: bool,
    pub calendar_ids: BTreeSet<String>,
    pub task_list_ids: BTreeSet<String>,
    pub task_lists_loaded: bool,
}

/// Latest foreground navigation wins while required reads are accumulated.
/// A stale ticket can never clear or replace the active generation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkspaceRefreshCoordinator {
    active: Option<RefreshTicket<WorkspaceRefreshQuery>>,
    pending: Option<WorkspaceRefreshQuery>,
    next_generation: u64,
}

impl WorkspaceRefreshCoordinator {
    pub fn active(&self) -> Option<&RefreshTicket<WorkspaceRefreshQuery>> {
        self.active.as_ref()
    }

    pub fn request(
        &mut self,
        query: WorkspaceRefreshQuery,
    ) -> Option<RefreshTicket<WorkspaceRefreshQuery>> {
        let Some(active) = self.active.as_ref() else {
            return Some(self.start(query));
        };

        if query.purpose != WorkspaceRefreshPurpose::Foreground {
            return None;
        }
        if active.key == query && self.pending.is_none() {
            return None;
        }

        self.pending = Some(match self.pending.take() {
            Some(pending) => merge(&pending, &query),
            None => query,
        });
        None
    }

    pub fn finish(
        &mut self,
        ticket: &RefreshTicket<WorkspaceRefreshQuery>,
        read: Option<&RefreshReadSummary>,
        discard_active: bool,
    ) -> RefreshFinish<WorkspaceRefreshQuery> {
        if self.active.as_ref() != Some(ticket) {
            return RefreshFinish::Ignored;
        }

        let requested = self.pending.take();
        self.active = None;
        let Some(requested) = requested else {
            return RefreshFinish::Accepted;
        };

        let Some(read) = read else {
            // Foreground work remains required after failure. Failed
            // speculative work is superseded by the new foreground request.
            let retry =
                if ticket.key.purpose == WorkspaceRefreshPurpose::Foreground && !discard_active {
                    merge(&ticket.key, &requested)
                } else {
                    requested
                };
            return RefreshFinish::Superseded(self.start(retry));
        };

        let Some(residual) = remaining(&requested, read, ticket) else {
            return RefreshFinish::Accepted;
        };
        RefreshFinish::Superseded(self.start(residual))
    }

    fn start(&mut self, query: WorkspaceRefreshQuery) -> RefreshTicket<WorkspaceRefreshQuery> {
        self.next_generation += 1;
        let ticket = RefreshTicket {
            generation: self.next_generation,
            key: query,
        };
        self.active = Some(ticket.clone());
        ticket
    }
}

fn remaining(
    query: &WorkspaceRefreshQuery,
    read: &RefreshReadSummary,
    ticket: &RefreshTicket<WorkspaceRefreshQuery>,
) -> Option<WorkspaceRefreshQuery> {
    // A later explicit refresh is not satisfied by an older request.
    if query.request_id.is_some() && query.request_id != ticket.key.request_id {
        return Some(query.clone());
    }

    let covered = read.range.covers(&query.range);
    let needs_calendar = matches!(
        query.scope,
        WorkspaceRefreshScope::Full | WorkspaceRefreshScope::CalendarRange
    ) && !(read.complete_calendar && covered);
    let needs_tasks = matches!(
        query.scope,
        WorkspaceRefreshScope::Full | WorkspaceRefreshScope::Tasks
    ) && !read.complete_tasks;

    let calendar_ids = if covered {
        difference(&query.calendar_ids, &read.calendar_ids)
    } else {
        query.calendar_ids.clone()
    };
    let task_list_ids = if read.complete_tasks {
        BTreeSet::new()
    } else {
        difference(&query.task_list_ids, &read.task_list_ids)
    };
    let refresh_task_lists = query.refresh_task_lists && !read.task_lists_loaded;

    if !needs_calendar
        && !needs_tasks
        && calendar_ids.is_empty()
        && task_list_ids.is_empty()
        && !refresh_task_lists
    {
        return None;
    }

    let scope = if needs_calendar && needs_tasks {
        WorkspaceRefreshScope::Full
    } else if needs_calendar {
        WorkspaceRefreshScope::CalendarRange
    } else if needs_tasks {
        WorkspaceRefreshScope::Tasks
    } else {
        WorkspaceRefreshScope::Targeted
    };

    Some(WorkspaceRefreshQuery {
        range: query.range.clone(),
        scope,
        request_id: query.request_id,
        task_list_ids,
        calendar_ids,
        refresh_task_lists,
        purpose: query.purpose,
    })
}

fn merge(
    previous: &WorkspaceRefreshQuery,
    latest: &WorkspaceRefreshQuery,
) -> WorkspaceRefreshQuery {
    let calendar = [previous.scope, latest.scope].contains(&WorkspaceRefreshScope::CalendarRange);
    let tasks = [previous.scope, latest.scope].contains(&WorkspaceRefreshScope::Tasks);
    let scope = if [previous.scope, latest.scope].contains(&WorkspaceRefreshScope::Full)
        || (calendar && tasks)
    {
        WorkspaceRefreshScope::Full
    } else if calendar {
        WorkspaceRefreshScope::CalendarRange
    } else if tasks {
        WorkspaceRefreshScope::Tasks
    } else {
        WorkspaceRefreshScope::Targeted
    };

    WorkspaceRefreshQuery {
        range: latest.range.clone(),
        scope,
        request_id: latest.request_id.or(previous.request_id),
        task_list_ids: previous
            .task_list_ids
            .union(&latest.task_list_ids)
            .cloned()
            .collect(),
        calendar_ids: previous
            .calendar_ids
            .union(&latest.calendar_ids)
            .cloned()
            .collect(),
        refresh_task_lists: previous.refresh_task_lists || latest.refresh_task_lists,
        // The source coordinator only merges foreground pending work.
        purpose: WorkspaceRefreshPurpose::Foreground,
    }
}

fn difference(left: &BTreeSet<String>, right: &BTreeSet<String>) -> BTreeSet<String> {
    left.difference(right).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::{
        LatestWinsRefreshCoordinator, RefreshFinish, RefreshRange, RefreshReadSummary,
        WorkspaceRefreshCoordinator, WorkspaceRefreshPurpose, WorkspaceRefreshQuery,
        WorkspaceRefreshScope,
    };
    use chrono::{NaiveDate, TimeZone, Utc};
    use chrono_tz::Tz;
    use std::collections::BTreeSet;

    fn set(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn range(day: u32) -> RefreshRange {
        let zone: Tz = "Europe/Moscow".parse().unwrap();
        let local = NaiveDate::from_ymd_opt(2026, 12, day)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        let start = zone
            .from_local_datetime(&local)
            .single()
            .unwrap()
            .with_timezone(&Utc);
        let end_local = local + chrono::Days::new(1);
        let end = zone
            .from_local_datetime(&end_local)
            .single()
            .unwrap()
            .with_timezone(&Utc);
        RefreshRange::new(start, end, zone).unwrap()
    }

    fn query(range: RefreshRange, scope: WorkspaceRefreshScope) -> WorkspaceRefreshQuery {
        WorkspaceRefreshQuery::new(range, scope)
    }

    fn read(range: RefreshRange) -> RefreshReadSummary {
        RefreshReadSummary {
            range,
            complete_calendar: false,
            complete_tasks: false,
            calendar_ids: BTreeSet::new(),
            task_list_ids: BTreeSet::new(),
            task_lists_loaded: false,
        }
    }

    #[test]
    fn foreground_navigation_coalesces_to_latest_range_and_unions_required_ids() {
        let mut coordinator = WorkspaceRefreshCoordinator::default();
        let mut first = query(range(1), WorkspaceRefreshScope::CalendarRange);
        first.calendar_ids = set(&["c-old"]);
        let first_ticket = coordinator.request(first).unwrap();

        let mut second = query(range(2), WorkspaceRefreshScope::Tasks);
        second.task_list_ids = set(&["tasks-a"]);
        assert!(coordinator.request(second).is_none());
        let mut third = query(range(3), WorkspaceRefreshScope::Targeted);
        third.calendar_ids = set(&["c-new"]);
        third.task_list_ids = set(&["tasks-b"]);
        assert!(coordinator.request(third).is_none());

        let result = coordinator.finish(&first_ticket, None, false);
        let RefreshFinish::Superseded(next) = result else {
            panic!("queued foreground work should start after the active read")
        };
        assert_eq!(next.key.range, range(3));
        assert_eq!(next.key.scope, WorkspaceRefreshScope::Full);
        assert_eq!(next.key.calendar_ids, set(&["c-new", "c-old"]));
        assert_eq!(next.key.task_list_ids, set(&["tasks-a", "tasks-b"]));
    }

    #[test]
    fn a_completed_partial_read_retries_only_the_residual_scope() {
        let mut coordinator = WorkspaceRefreshCoordinator::default();
        let first_ticket = coordinator
            .request(query(range(1), WorkspaceRefreshScope::CalendarRange))
            .unwrap();
        let mut requested = query(range(2), WorkspaceRefreshScope::Full);
        requested.calendar_ids = set(&["c1", "c2"]);
        requested.task_list_ids = set(&["l1", "l2"]);
        requested.refresh_task_lists = true;
        coordinator.request(requested);

        let mut summary = read(range(2));
        summary.complete_calendar = true;
        summary.calendar_ids = set(&["c1"]);
        summary.task_list_ids = set(&["l1"]);
        summary.task_lists_loaded = true;
        let result = coordinator.finish(&first_ticket, Some(&summary), false);
        let RefreshFinish::Superseded(residual) = result else {
            panic!("incomplete task and calendar reads should leave work")
        };
        assert_eq!(residual.key.scope, WorkspaceRefreshScope::Tasks);
        assert_eq!(residual.key.calendar_ids, set(&["c2"]));
        assert_eq!(residual.key.task_list_ids, set(&["l2"]));
        assert!(!residual.key.refresh_task_lists);
    }

    #[test]
    fn explicit_new_request_id_is_not_satisfied_by_an_older_read() {
        let mut coordinator = WorkspaceRefreshCoordinator::default();
        let mut active_query = query(range(1), WorkspaceRefreshScope::CalendarRange);
        active_query.request_id = Some(10);
        let first_ticket = coordinator.request(active_query).unwrap();
        let mut next = query(range(2), WorkspaceRefreshScope::CalendarRange);
        next.request_id = Some(11);
        coordinator.request(next.clone());

        let mut completed = read(range(2));
        completed.complete_calendar = true;
        let result = coordinator.finish(&first_ticket, Some(&completed), false);
        let RefreshFinish::Superseded(residual) = result else {
            panic!("explicitly newer request should remain queued")
        };
        assert_eq!(residual.key, next);
    }

    #[test]
    fn failed_foreground_work_is_merged_but_discarded_or_speculative_work_is_not_retried() {
        let mut coordinator = WorkspaceRefreshCoordinator::default();
        let mut active_query = query(range(1), WorkspaceRefreshScope::Tasks);
        active_query.task_list_ids = set(&["a"]);
        let foreground = coordinator.request(active_query).unwrap();
        let mut pending = query(range(2), WorkspaceRefreshScope::CalendarRange);
        pending.calendar_ids = set(&["c"]);
        coordinator.request(pending);
        let RefreshFinish::Superseded(retry) = coordinator.finish(&foreground, None, false) else {
            panic!("failed foreground read must retry outstanding work")
        };
        assert_eq!(retry.key.scope, WorkspaceRefreshScope::Full);
        assert_eq!(retry.key.task_list_ids, set(&["a"]));

        let mut coordinator = WorkspaceRefreshCoordinator::default();
        let mut speculative = query(range(1), WorkspaceRefreshScope::CalendarRange);
        speculative.purpose = WorkspaceRefreshPurpose::Prefetch;
        let speculative_ticket = coordinator.request(speculative).unwrap();
        let mut foreground = query(range(2), WorkspaceRefreshScope::Tasks);
        foreground.task_list_ids = set(&["b"]);
        coordinator.request(foreground.clone());
        let RefreshFinish::Superseded(next) = coordinator.finish(&speculative_ticket, None, false)
        else {
            panic!("failed prefetch should hand off to foreground request")
        };
        assert_eq!(next.key, foreground);

        let mut coordinator = WorkspaceRefreshCoordinator::default();
        let active = coordinator
            .request(query(range(1), WorkspaceRefreshScope::Tasks))
            .unwrap();
        let mut pending = query(range(2), WorkspaceRefreshScope::CalendarRange);
        pending.calendar_ids = set(&["c"]);
        coordinator.request(pending.clone());
        let RefreshFinish::Superseded(discarded) = coordinator.finish(&active, None, true) else {
            panic!("discarded active work should leave only the queued request")
        };
        assert_eq!(discarded.key, pending);
    }

    #[test]
    fn duplicate_non_foreground_request_is_ignored_and_stale_ticket_cannot_finish() {
        let mut coordinator = WorkspaceRefreshCoordinator::default();
        let mut speculative = query(range(1), WorkspaceRefreshScope::CalendarRange);
        speculative.purpose = WorkspaceRefreshPurpose::Revalidation;
        let first = coordinator.request(speculative.clone()).unwrap();
        assert!(coordinator.request(speculative).is_none());

        let mut newer = query(range(2), WorkspaceRefreshScope::Tasks);
        newer.task_list_ids = set(&["l"]);
        coordinator.request(newer);
        let RefreshFinish::Superseded(next) = coordinator.finish(&first, None, false) else {
            panic!("foreground request should replace failed speculative work")
        };
        assert_eq!(next.key.scope, WorkspaceRefreshScope::Tasks);
        assert_eq!(
            coordinator.finish(&first, None, false),
            RefreshFinish::Ignored
        );
        assert_eq!(coordinator.active(), Some(&next));
    }

    #[test]
    fn targeted_query_reuses_matching_coverage_and_expands_when_it_does_not_cover() {
        let covered = RefreshRange::new(
            range(1).start,
            range(4).start,
            "Europe/Moscow".parse().unwrap(),
        )
        .unwrap();
        let requested = range(2);
        let query = WorkspaceRefreshQuery::targeted(
            requested.clone(),
            Some(&covered),
            set(&["list"]),
            set(&["calendar"]),
            7,
        );
        assert_eq!(query.scope, WorkspaceRefreshScope::Targeted);
        assert_eq!(query.range, covered);
        assert_eq!(query.request_id, Some(7));

        let not_covered = WorkspaceRefreshQuery::targeted(
            requested.clone(),
            None,
            set(&["list"]),
            set(&["calendar"]),
            8,
        );
        assert_eq!(not_covered.scope, WorkspaceRefreshScope::CalendarRange);
        assert_eq!(not_covered.range, requested);
    }

    #[test]
    fn latest_wins_coordinator_replaces_pending_work_and_ignores_stale_tickets() {
        let mut coordinator = LatestWinsRefreshCoordinator::default();
        let first = coordinator.request("day-1").unwrap();
        assert!(coordinator.request("day-2").is_none());
        assert!(coordinator.request("day-3").is_none());
        let RefreshFinish::Superseded(next) = coordinator.finish(&first) else {
            panic!("the latest pending key should start after the active key")
        };
        assert_eq!(next.key, "day-3");
        assert_eq!(coordinator.finish(&first), RefreshFinish::Ignored);

        assert!(coordinator.request("day-4").is_none());
        assert!(coordinator.request("day-3").is_none());
        assert_eq!(coordinator.finish(&next), RefreshFinish::Accepted);
    }
}
