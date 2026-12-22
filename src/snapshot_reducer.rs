//! Applies only typed, read-back-verified mutations to the local workspace.
//!
//! The transport boundary is responsible for proving that a mutation matches
//! the requested resource. This module owns the resulting snapshot update and
//! always uses composite Google identities for tasks and calendar events.

use crate::calendar_cache::CalendarRangeCache;
use crate::domain::{
    CalendarEvent, CalendarEventIdentity, CalendarInfo, GoogleTask, TaskList, TaskSelectionIdentity,
};
use crate::workspace_snapshot::WorkspaceSnapshot;
use std::collections::{BTreeSet, HashSet};

/// A mutation result that has already passed the transport's exact read-back
/// verification. Unverified acknowledgements have no reducer representation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VerifiedMutation {
    TaskUpsert(GoogleTask),
    TaskMove {
        source: TaskSelectionIdentity,
        task: GoogleTask,
    },
    TaskDelete(TaskSelectionIdentity),
    EventUpsert(CalendarEvent),
    EventDelete(CalendarEventIdentity),
    CalendarUpsert(CalendarInfo),
    TaskListUpsert(TaskList),
    TaskListDelete(String),
}

/// Applies a single verified mutation and returns a new snapshot.
pub fn apply(mutation: &VerifiedMutation, snapshot: &WorkspaceSnapshot) -> WorkspaceSnapshot {
    let mut updated = snapshot.clone();
    match mutation {
        VerifiedMutation::TaskUpsert(task) => apply_task(task, &mut updated),
        VerifiedMutation::TaskMove { source, task } => {
            remove_task(&mut updated, source);
            apply_task(task, &mut updated);
        }
        VerifiedMutation::TaskDelete(identity) => remove_task(&mut updated, identity),
        VerifiedMutation::EventUpsert(event) => {
            updated = CalendarRangeCache::applying(Some(event), &event.identity(), &updated);
            if let Some(index) = updated
                .events
                .iter()
                .position(|existing| existing.identity() == event.identity())
            {
                updated.events[index] = event.clone();
            } else {
                updated.events.push(event.clone());
            }
        }
        VerifiedMutation::EventDelete(identity) => {
            updated = CalendarRangeCache::applying(None, identity, &updated);
            updated.events.retain(|event| event.identity() != *identity);
        }
        VerifiedMutation::CalendarUpsert(calendar) => {
            if let Some(index) = updated
                .calendars
                .iter()
                .position(|existing| existing.id == calendar.id)
            {
                updated.calendars[index] = calendar.clone();
            } else {
                updated.calendars.push(calendar.clone());
            }
        }
        VerifiedMutation::TaskListUpsert(list) => {
            if let Some(index) = updated
                .task_lists
                .iter()
                .position(|existing| existing.id == list.id)
            {
                updated.task_lists[index] = list.clone();
            } else {
                updated.task_lists.push(list.clone());
            }
        }
        VerifiedMutation::TaskListDelete(list_id) => {
            updated.task_lists.retain(|list| list.id != *list_id);
            updated.tasks.retain(|task| task.task_list_id != *list_id);
        }
    }
    updated
}

/// Removes a batch of task identities whose remote deletes were verified.
/// Reapplying the same verified batch is harmless.
pub fn apply_completed_task_deletes(
    identities: &[TaskSelectionIdentity],
    snapshot: &WorkspaceSnapshot,
) -> WorkspaceSnapshot {
    let identities: HashSet<_> = identities.iter().cloned().collect();
    let mut updated = snapshot.clone();
    updated
        .tasks
        .retain(|task| !identities.contains(&task.selection_identity()));
    updated
}

/// Lists task boards that need reconciliation after a verified task write.
pub fn affected_task_list_ids(mutation: &VerifiedMutation) -> BTreeSet<String> {
    match mutation {
        VerifiedMutation::TaskUpsert(task) => BTreeSet::from([task.task_list_id.clone()]),
        VerifiedMutation::TaskMove { source, task } => {
            BTreeSet::from([source.task_list_id.clone(), task.task_list_id.clone()])
        }
        VerifiedMutation::TaskDelete(_)
        | VerifiedMutation::EventUpsert(_)
        | VerifiedMutation::EventDelete(_)
        | VerifiedMutation::CalendarUpsert(_)
        | VerifiedMutation::TaskListUpsert(_)
        | VerifiedMutation::TaskListDelete(_) => BTreeSet::new(),
    }
}

fn apply_task(task: &GoogleTask, snapshot: &mut WorkspaceSnapshot) {
    let identity = task.selection_identity();
    if task.deleted {
        remove_task(snapshot, &identity);
    } else if let Some(index) = snapshot
        .tasks
        .iter()
        .position(|existing| existing.selection_identity() == identity)
    {
        snapshot.tasks[index] = task.clone();
    } else {
        snapshot.tasks.push(task.clone());
    }
}

fn remove_task(snapshot: &mut WorkspaceSnapshot, identity: &TaskSelectionIdentity) {
    snapshot
        .tasks
        .retain(|task| task.selection_identity() != *identity);
}

#[cfg(test)]
mod tests {
    use super::{VerifiedMutation, affected_task_list_ids, apply, apply_completed_task_deletes};
    use crate::calendar_cache::CalendarRangeCache;
    use crate::calendar_ranges::CalendarDateRange;
    use crate::domain::{
        CalendarEvent, CalendarEventIdentity, CalendarInfo, GoogleTask, TaskList,
        TaskSelectionIdentity,
    };
    use crate::workspace_snapshot::{
        CalendarRangeCacheEntry, CalendarRangeCoverage, WorkspaceSnapshot,
    };
    use chrono::{DateTime, NaiveDate, TimeZone, Utc};
    use chrono_tz::Tz;
    use std::collections::BTreeSet;

    fn task(id: &str, list_id: &str, title: &str) -> GoogleTask {
        GoogleTask {
            id: id.to_owned(),
            task_list_id: list_id.to_owned(),
            title: title.to_owned(),
            notes: None,
            due: None,
            completed: false,
            deleted: false,
            updated: None,
            position: None,
            parent: None,
        }
    }

    fn calendar(id: &str, title: &str) -> CalendarInfo {
        CalendarInfo {
            id: id.to_owned(),
            title: title.to_owned(),
            access_role: "owner".to_owned(),
            time_zone_id: Some("UTC".to_owned()),
            color_hex: None,
            default_reminders: Some(Vec::new()),
        }
    }

    fn event(json: &str, calendar_id: &str) -> CalendarEvent {
        CalendarEvent::from_api_json(json, calendar_id).unwrap()
    }

    fn instant(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn range(start: &str, end: &str, time_zone: Tz) -> CalendarDateRange {
        let start = NaiveDate::parse_from_str(start, "%Y-%m-%d")
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        let end_exclusive = NaiveDate::parse_from_str(end, "%Y-%m-%d")
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        CalendarDateRange {
            start: time_zone
                .from_local_datetime(&start)
                .single()
                .unwrap()
                .with_timezone(&Utc),
            end_exclusive: time_zone
                .from_local_datetime(&end_exclusive)
                .single()
                .unwrap()
                .with_timezone(&Utc),
            time_zone,
        }
    }

    fn cached_snapshot(first: &CalendarDateRange, second: &CalendarDateRange) -> WorkspaceSnapshot {
        let old_event = event(
            r#"{"id":"same","summary":"Before","start":{"date":"2026-10-06"},"end":{"date":"2026-10-07"}}"#,
            "calendar",
        );
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.calendars = vec![calendar("calendar", "Calendar"), calendar("other", "Other")];
        snapshot.events = vec![old_event.clone()];
        snapshot.calendar_coverage = Some(CalendarRangeCoverage::from_range(first));
        snapshot.calendar_range_entries = Some(vec![
            CalendarRangeCacheEntry {
                coverage: CalendarRangeCoverage::from_range(first),
                calendar_ids: vec!["calendar".to_owned(), "other".to_owned()],
                events: vec![old_event],
                fetched_at: instant("2026-10-05T00:00:00Z"),
                last_used_at: instant("2026-10-05T00:00:00Z"),
            },
            CalendarRangeCacheEntry {
                coverage: CalendarRangeCoverage::from_range(second),
                calendar_ids: vec!["calendar".to_owned(), "other".to_owned()],
                events: Vec::new(),
                fetched_at: instant("2026-10-05T00:00:00Z"),
                last_used_at: instant("2026-10-05T00:00:00Z"),
            },
        ]);
        snapshot
    }

    #[test]
    fn task_upsert_move_and_delete_use_composite_identity() {
        let same_elsewhere = task("same", "other", "Keep this board's task");
        let original = task("same", "source", "Before move");
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.tasks = vec![original.clone(), same_elsewhere.clone()];

        let edited = task("same", "source", "Verified edit");
        let upsert = VerifiedMutation::TaskUpsert(edited.clone());
        let once = apply(&upsert, &snapshot);
        let twice = apply(&upsert, &once);
        assert_eq!(twice.tasks, vec![edited, same_elsewhere.clone()]);

        let moved = task("new-id", "destination", "Moved task");
        let move_mutation = VerifiedMutation::TaskMove {
            source: original.selection_identity(),
            task: moved.clone(),
        };
        assert_eq!(
            affected_task_list_ids(&move_mutation),
            BTreeSet::from(["source".to_owned(), "destination".to_owned()])
        );
        let moved_snapshot = apply(&move_mutation, &snapshot);
        assert_eq!(moved_snapshot.tasks, vec![same_elsewhere.clone(), moved]);

        let deleted = apply(
            &VerifiedMutation::TaskDelete(TaskSelectionIdentity {
                task_list_id: "source".to_owned(),
                task_id: "same".to_owned(),
            }),
            &snapshot,
        );
        assert_eq!(deleted.tasks, vec![same_elsewhere]);
    }

    #[test]
    fn task_tombstone_and_completed_delete_batch_are_idempotent() {
        let first = task("same", "one", "First");
        let second = task("same", "two", "Second");
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.tasks = vec![first.clone(), second.clone()];
        let identity = first.selection_identity();
        let deleted = apply_completed_task_deletes(std::slice::from_ref(&identity), &snapshot);
        assert_eq!(deleted.tasks, vec![second.clone()]);
        assert_eq!(apply_completed_task_deletes(&[identity], &deleted), deleted);

        let mut tombstone = task("same", "one", "");
        tombstone.deleted = true;
        snapshot = apply(&VerifiedMutation::TaskUpsert(tombstone), &snapshot);
        assert_eq!(snapshot.tasks, vec![second.clone()]);
    }

    #[test]
    fn event_move_updates_every_cached_range_and_delete_keeps_other_calendar_identity() {
        let zone: Tz = "UTC".parse().unwrap();
        let first = range("2026-10-05", "2026-10-12", zone);
        let second = range("2026-10-12", "2026-10-19", zone);
        let snapshot = cached_snapshot(&first, &second);
        let moved = event(
            r#"{"id":"same","summary":"After","start":{"date":"2026-10-13"},"end":{"date":"2026-10-14"}}"#,
            "calendar",
        );

        let updated = apply(&VerifiedMutation::EventUpsert(moved.clone()), &snapshot);
        assert!(
            CalendarRangeCache::activate(&first, &updated, instant("2026-10-20T00:00:00Z"))
                .unwrap()
                .events
                .is_empty()
        );
        assert_eq!(
            CalendarRangeCache::activate(&second, &updated, instant("2026-10-20T00:00:00Z"))
                .unwrap()
                .events,
            vec![moved.clone()]
        );

        let other_calendar_event = event(
            r#"{"id":"same","summary":"Other calendar","start":{"date":"2026-10-13"},"end":{"date":"2026-10-14"}}"#,
            "other",
        );
        let mut with_duplicate = updated;
        with_duplicate.events.push(other_calendar_event.clone());
        let deleted = apply(
            &VerifiedMutation::EventDelete(CalendarEventIdentity {
                calendar_id: "calendar".to_owned(),
                event_id: "same".to_owned(),
            }),
            &with_duplicate,
        );
        assert_eq!(deleted.events, vec![other_calendar_event]);
        assert!(
            CalendarRangeCache::activate(&second, &deleted, instant("2026-10-20T00:00:00Z"))
                .unwrap()
                .events
                .is_empty()
        );
    }

    #[test]
    fn calendar_and_task_list_upserts_replace_by_identity_and_list_delete_cleans_tasks() {
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.calendars = vec![calendar("calendar", "Before")];
        snapshot.task_lists = vec![TaskList {
            id: "list".to_owned(),
            title: "Before".to_owned(),
            updated: None,
        }];
        snapshot.tasks = vec![task("first", "list", "One"), task("second", "keep", "Two")];

        snapshot = apply(
            &VerifiedMutation::CalendarUpsert(calendar("calendar", "After")),
            &snapshot,
        );
        assert_eq!(snapshot.calendars.len(), 1);
        assert_eq!(snapshot.calendars[0].title, "After");
        snapshot = apply(
            &VerifiedMutation::CalendarUpsert(calendar("new-calendar", "New")),
            &snapshot,
        );
        assert_eq!(snapshot.calendars.len(), 2);

        snapshot = apply(
            &VerifiedMutation::TaskListUpsert(TaskList {
                id: "list".to_owned(),
                title: "After".to_owned(),
                updated: None,
            }),
            &snapshot,
        );
        assert_eq!(snapshot.task_lists.len(), 1);
        assert_eq!(snapshot.task_lists[0].title, "After");
        snapshot = apply(
            &VerifiedMutation::TaskListUpsert(TaskList {
                id: "extra".to_owned(),
                title: "Extra".to_owned(),
                updated: None,
            }),
            &snapshot,
        );

        let deleted = apply(
            &VerifiedMutation::TaskListDelete("list".to_owned()),
            &snapshot,
        );
        assert_eq!(
            deleted
                .task_lists
                .iter()
                .map(|list| list.id.as_str())
                .collect::<Vec<_>>(),
            ["extra"]
        );
        assert_eq!(deleted.tasks, vec![task("second", "keep", "Two")]);
    }
}
