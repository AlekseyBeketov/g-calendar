use crate::calendar_policy::CalendarTimeGridLayout;
use crate::calendar_ranges::{CalendarDatePolicy, CalendarDateRange, CalendarPresentationMode};
use crate::domain::{CalendarEvent, CalendarEventIdentity, CalendarInfo, DateOnly, ModelError};
use crate::workspace_snapshot::{
    CalendarRangeCacheEntry, CalendarRangeCoverage, WorkspaceSnapshot,
};
use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use std::collections::{HashMap, HashSet};

/// Bounded cache policy for calendar ranges and calendar metadata.
pub struct CalendarRangeCache;

impl CalendarRangeCache {
    pub const CAPACITY: usize = 5;
    pub const METADATA_TTL: TimeDelta = TimeDelta::minutes(15);
    pub const RANGE_TTL: TimeDelta = TimeDelta::minutes(5);

    /// Reads the multi-range cache, or adapts a legacy single-range snapshot.
    pub fn entries(snapshot: &WorkspaceSnapshot) -> Vec<CalendarRangeCacheEntry> {
        if let Some(entries) = &snapshot.calendar_range_entries {
            return entries.clone();
        }
        let Some(coverage) = &snapshot.calendar_coverage else {
            return Vec::new();
        };
        let fetched_at = snapshot.calendar_fetched_at.unwrap_or(snapshot.fetched_at);
        vec![CalendarRangeCacheEntry {
            coverage: coverage.clone(),
            calendar_ids: Self::calendar_ids(snapshot),
            events: snapshot.events.clone(),
            fetched_at,
            last_used_at: fetched_at,
        }]
    }

    pub fn metadata_is_fresh(snapshot: &WorkspaceSnapshot, now: DateTime<Utc>) -> bool {
        snapshot
            .calendar_metadata_fetched_at
            .is_some_and(|fetched| now >= fetched && now - fetched < Self::METADATA_TTL)
    }

    pub fn needs_revalidation(fetched_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
        now - fetched_at >= Self::RANGE_TTL
    }

    /// Activates the narrowest cached range covering the requested display range.
    pub fn activate(
        range: &CalendarDateRange,
        snapshot: &WorkspaceSnapshot,
        now: DateTime<Utc>,
    ) -> Option<WorkspaceSnapshot> {
        let mut entries = Self::entries(snapshot);
        let ids = Self::calendar_ids(snapshot);
        let mut candidates: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                (entry.calendar_ids == ids && entry.coverage.covers(range)).then_some(index)
            })
            .collect();

        candidates.sort_by(|left, right| {
            let left_entry = &entries[*left];
            let right_entry = &entries[*right];
            let left_width = left_entry.coverage.end_exclusive - left_entry.coverage.start;
            let right_width = right_entry.coverage.end_exclusive - right_entry.coverage.start;
            left_width
                .cmp(&right_width)
                .then_with(|| right_entry.fetched_at.cmp(&left_entry.fetched_at))
        });
        let index = *candidates.first()?;
        entries[index].last_used_at = now;
        let selected_coverage = entries[index].coverage.clone();

        let mut activated = snapshot.clone();
        activated.events = entries[index].events.clone();
        activated.calendar_coverage = Some(selected_coverage.clone());
        activated.calendar_fetched_at = Some(entries[index].fetched_at);
        activated.calendar_range_entries =
            Some(Self::bounded(entries, Some(&selected_coverage), &ids));
        Some(activated)
    }

    pub fn storing(
        events: Vec<CalendarEvent>,
        range: &CalendarDateRange,
        calendar_ids: &[String],
        fetched_at: DateTime<Utc>,
        snapshot: &WorkspaceSnapshot,
    ) -> WorkspaceSnapshot {
        let mut entries = Self::entries(snapshot);
        let coverage = CalendarRangeCoverage::from_range(range);
        let ids = sorted_ids(calendar_ids.iter().cloned());
        entries.retain(|entry| {
            entry.calendar_ids != ids || !ranges_overlap(&entry.coverage, &coverage)
        });
        entries.push(CalendarRangeCacheEntry {
            coverage,
            calendar_ids: ids,
            events,
            fetched_at,
            last_used_at: fetched_at,
        });

        let current_ids = Self::calendar_ids(snapshot);
        let mut updated = snapshot.clone();
        updated.calendar_range_entries = Some(Self::bounded(
            entries.clone(),
            snapshot.calendar_coverage.as_ref(),
            &current_ids,
        ));
        if let Some(current) = &updated.calendar_coverage
            && !entries
                .iter()
                .any(|entry| entry.coverage == *current && entry.calendar_ids == current_ids)
        {
            updated.calendar_coverage = None;
        }
        updated
    }

    pub fn replacing(
        calendar_ids: &HashSet<String>,
        events: &[CalendarEvent],
        range: &CalendarDateRange,
        fetched_at: DateTime<Utc>,
        snapshot: &WorkspaceSnapshot,
    ) -> Result<WorkspaceSnapshot, ModelError> {
        let mut entries = Self::entries(snapshot);
        let coverage = CalendarRangeCoverage::from_range(range);
        let ids = Self::calendar_ids(snapshot);
        let all_calendar_ids: HashSet<String> = ids.iter().cloned().collect();
        let Some(index) = entries
            .iter()
            .position(|entry| entry.coverage == coverage && entry.calendar_ids == ids)
        else {
            return Err(ModelError::InvalidResponse("targeted_calendar_coverage"));
        };

        entries[index]
            .events
            .retain(|event| !calendar_ids.contains(&event.calendar_id));
        entries[index].events.extend_from_slice(events);
        if calendar_ids == &all_calendar_ids {
            entries[index].fetched_at = fetched_at;
        }
        let replacement = entries[index].clone();
        entries.retain(|entry| {
            entry.calendar_ids != ids
                || entry.coverage == coverage
                || !ranges_overlap(&entry.coverage, &coverage)
        });

        let mut updated = snapshot.clone();
        updated.calendar_range_entries = Some(entries);
        if updated.calendar_coverage.as_ref() == Some(&coverage) {
            updated.events = replacement.events;
            updated.calendar_fetched_at = Some(replacement.fetched_at);
        } else if updated
            .calendar_coverage
            .as_ref()
            .is_some_and(|current| ranges_overlap(current, &coverage))
        {
            updated.calendar_coverage = None;
        }
        Ok(updated)
    }

    /// Applies a verified event write to every cached range that contains it.
    pub fn applying(
        event: Option<&CalendarEvent>,
        identity: &CalendarEventIdentity,
        snapshot: &WorkspaceSnapshot,
    ) -> WorkspaceSnapshot {
        let mut updated = snapshot.clone();
        let mut entries = Self::entries(snapshot);
        for entry in &mut entries {
            let existing = entry.events.iter().position(|candidate| {
                candidate.calendar_id == identity.calendar_id && candidate.id == identity.event_id
            });
            entry.events.retain(|candidate| {
                candidate.calendar_id != identity.calendar_id || candidate.id != identity.event_id
            });
            if let Some(event) = event
                && entry.calendar_ids.contains(&event.calendar_id)
                && Self::event_overlaps(event, &entry.coverage)
            {
                let insertion_index = existing
                    .unwrap_or(entry.events.len())
                    .min(entry.events.len());
                entry.events.insert(insertion_index, event.clone());
            }
        }
        updated.calendar_range_entries = Some(entries);
        updated
    }

    pub fn event_overlaps(event: &CalendarEvent, coverage: &CalendarRangeCoverage) -> bool {
        let Ok(zone) = coverage.time_zone_id.parse::<Tz>() else {
            return false;
        };
        let start = event
            .start
            .instant
            .map(|instant| instant.with_timezone(&Utc))
            .or_else(|| {
                event
                    .start
                    .date_only
                    .and_then(|date| local_day_start(date, zone))
            });
        let end = event
            .end
            .instant
            .map(|instant| instant.with_timezone(&Utc))
            .or_else(|| {
                event
                    .end
                    .date_only
                    .and_then(|date| local_day_start(date, zone))
            });
        match (start, end) {
            (Some(start), Some(end)) => start < coverage.end_exclusive && end > coverage.start,
            _ => false,
        }
    }

    fn calendar_ids(snapshot: &WorkspaceSnapshot) -> Vec<String> {
        sorted_ids(
            snapshot
                .calendars
                .iter()
                .map(|calendar| calendar.id.clone()),
        )
    }

    fn bounded(
        mut entries: Vec<CalendarRangeCacheEntry>,
        protect_coverage: Option<&CalendarRangeCoverage>,
        calendar_ids: &[String],
    ) -> Vec<CalendarRangeCacheEntry> {
        entries.sort_by(|left, right| {
            let left_protected =
                Some(&left.coverage) == protect_coverage && left.calendar_ids == calendar_ids;
            let right_protected =
                Some(&right.coverage) == protect_coverage && right.calendar_ids == calendar_ids;
            right_protected
                .cmp(&left_protected)
                .then_with(|| right.last_used_at.cmp(&left.last_used_at))
        });
        entries.truncate(Self::CAPACITY);
        entries
    }
}

fn local_day_start(date: DateOnly, zone: Tz) -> Option<DateTime<Utc>> {
    CalendarTimeGridLayout::day_interval(date, zone).map(|interval| interval.start)
}

fn ranges_overlap(left: &CalendarRangeCoverage, right: &CalendarRangeCoverage) -> bool {
    left.time_zone_id == right.time_zone_id
        && left.start < right.end_exclusive
        && left.end_exclusive > right.start
}

fn sorted_ids(ids: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut ids: Vec<_> = ids.into_iter().collect();
    ids.sort();
    ids
}

/// Offers one neighbouring week after a foreground range, with a bounded retry map.
/// The returned range is a suggestion only; the caller owns scheduling and completion.
#[derive(Default)]
pub struct CalendarNeighbourPrefetch {
    offered_at: HashMap<String, DateTime<Utc>>,
}

impl CalendarNeighbourPrefetch {
    pub fn neighbours(
        &mut self,
        range: &CalendarDateRange,
        calendars: &[CalendarInfo],
        snapshot: &WorkspaceSnapshot,
        now: DateTime<Utc>,
        first_weekday: u32,
    ) -> Vec<CalendarDateRange> {
        let Some(days) = CalendarDatePolicy::days(range) else {
            return Vec::new();
        };
        if days.len() > 7 {
            return Vec::new();
        }

        let Some(week) = CalendarDatePolicy::range_containing(
            range.start,
            CalendarPresentationMode::Week,
            range.time_zone,
            first_weekday,
        ) else {
            return Vec::new();
        };
        let Some(next_week_start) = CalendarDatePolicy::moving(
            week.start,
            1,
            CalendarPresentationMode::Week,
            range.time_zone,
        ) else {
            return Vec::new();
        };
        let Some(neighbour) = CalendarDatePolicy::range_containing(
            next_week_start,
            CalendarPresentationMode::Week,
            range.time_zone,
            first_weekday,
        ) else {
            return Vec::new();
        };
        if CalendarRangeCache::activate(&neighbour, snapshot, now).is_some() {
            return Vec::new();
        }

        let calendar_ids = sorted_ids(calendars.iter().map(|calendar| calendar.id.clone()));
        let key = format!(
            "{}:{}:{}",
            week.start.timestamp_millis(),
            range.time_zone,
            calendar_ids.join(",")
        );
        if self
            .offered_at
            .get(&key)
            .is_some_and(|offered| now - *offered < TimeDelta::seconds(60))
        {
            return Vec::new();
        }
        self.offered_at.insert(key, now);
        if self.offered_at.len() > 8 {
            let mut most_recent: Vec<_> = self
                .offered_at
                .iter()
                .map(|(key, offered)| (key.clone(), *offered))
                .collect();
            most_recent
                .sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
            for (key, _) in most_recent.into_iter().skip(8) {
                self.offered_at.remove(&key);
            }
        }
        vec![neighbour]
    }
}

#[cfg(test)]
mod tests {
    use super::CalendarRangeCache;
    use crate::calendar_policy::CalendarTimeGridLayout;
    use crate::calendar_ranges::{CalendarDatePolicy, CalendarDateRange, CalendarPresentationMode};
    use crate::domain::{CalendarEvent, CalendarEventIdentity, CalendarInfo, DateOnly, GoogleTask};
    use crate::workspace_snapshot::{CalendarRangeCoverage, WorkspaceSnapshot};
    use chrono::{DateTime, Utc};
    use chrono_tz::Tz;

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn range(start: &str, end: &str, zone: Tz) -> CalendarDateRange {
        let start_date = DateOnly::parse(start).unwrap();
        let end_date = DateOnly::parse(end).unwrap();
        let start = CalendarTimeGridLayout::day_interval(start_date, zone)
            .unwrap()
            .start;
        let end_exclusive = CalendarTimeGridLayout::day_interval(end_date, zone)
            .unwrap()
            .start;
        CalendarDateRange {
            start,
            end_exclusive,
            time_zone: zone,
        }
    }

    fn event(json: &str, calendar_id: &str) -> CalendarEvent {
        CalendarEvent::from_api_json(json, calendar_id).unwrap()
    }

    fn snapshot_with_calendar() -> WorkspaceSnapshot {
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.calendars = vec![CalendarInfo {
            id: "c".to_owned(),
            title: "Calendar".to_owned(),
            access_role: "owner".to_owned(),
            time_zone_id: Some("UTC".to_owned()),
            color_hex: None,
            default_reminders: Some(Vec::new()),
        }];
        snapshot
    }

    #[test]
    fn range_cache_ttls_match_the_inclusive_revalidation_boundaries() {
        let now = utc("2026-10-05T12:00:00Z");
        let mut snapshot = snapshot_with_calendar();
        snapshot.calendar_metadata_fetched_at = Some(now - chrono::TimeDelta::seconds(899));
        assert!(CalendarRangeCache::metadata_is_fresh(&snapshot, now));
        snapshot.calendar_metadata_fetched_at = Some(now - chrono::TimeDelta::minutes(15));
        assert!(!CalendarRangeCache::metadata_is_fresh(&snapshot, now));
        snapshot.calendar_metadata_fetched_at = Some(now + chrono::TimeDelta::seconds(1));
        assert!(!CalendarRangeCache::metadata_is_fresh(&snapshot, now));
        assert!(!CalendarRangeCache::needs_revalidation(
            now - chrono::TimeDelta::seconds(299),
            now
        ));
        assert!(CalendarRangeCache::needs_revalidation(
            now - chrono::TimeDelta::minutes(5),
            now
        ));
    }

    #[test]
    fn activating_a_b_then_a_restores_events_without_reverting_tasks() {
        let zone: Tz = "UTC".parse().unwrap();
        let first = range("2026-10-05", "2026-10-12", zone);
        let second = range("2026-10-12", "2026-10-19", zone);
        let now = utc("2026-10-05T12:00:00Z");
        let first_event = event(
            r#"{"id":"a","summary":"First","start":{"date":"2026-10-06"},"end":{"date":"2026-10-07"}}"#,
            "c",
        );
        let second_event = event(
            r#"{"id":"b","summary":"Second","start":{"date":"2026-10-13"},"end":{"date":"2026-10-14"}}"#,
            "c",
        );
        let task =
            GoogleTask::from_api_json(r#"{"id":"t","title":"Current task"}"#, "list").unwrap();
        let mut snapshot = snapshot_with_calendar();
        snapshot.calendar_coverage = Some(CalendarRangeCoverage::from_range(&first));
        snapshot.calendar_fetched_at = Some(now);
        snapshot.fetched_at = now;
        snapshot.events = vec![first_event.clone()];
        snapshot.tasks = vec![task.clone()];
        snapshot = CalendarRangeCache::storing(
            vec![second_event],
            &second,
            &["c".to_owned()],
            now + chrono::TimeDelta::seconds(1),
            &snapshot,
        );

        let returned =
            CalendarRangeCache::activate(&first, &snapshot, now + chrono::TimeDelta::seconds(2))
                .unwrap();
        assert_eq!(returned.events, vec![first_event]);
        assert_eq!(returned.tasks, vec![task]);
        assert_eq!(returned.calendar_fetched_at, Some(now));
        assert_eq!(
            returned.calendar_coverage,
            Some(CalendarRangeCoverage::from_range(&first))
        );
    }

    #[test]
    fn bounded_cache_preserves_visible_coverage_and_caps_at_five_entries() {
        let zone: Tz = "UTC".parse().unwrap();
        let first = range("2026-10-05", "2026-10-12", zone);
        let now = utc("2026-10-05T12:00:00Z");
        let mut snapshot = snapshot_with_calendar();
        snapshot.calendar_coverage = Some(CalendarRangeCoverage::from_range(&first));
        snapshot.calendar_fetched_at = Some(now);
        snapshot.fetched_at = now;

        for offset in 1..8 {
            let start = DateOnly::parse("2026-10-05")
                .unwrap()
                .checked_add_days(i64::from(offset * 7))
                .unwrap();
            let end = start.checked_add_days(7).unwrap();
            let current = range(&start.to_string(), &end.to_string(), zone);
            snapshot = CalendarRangeCache::storing(
                Vec::new(),
                &current,
                &["c".to_owned()],
                now + chrono::TimeDelta::seconds(i64::from(offset)),
                &snapshot,
            );
        }

        let entries = snapshot.calendar_range_entries.as_ref().unwrap();
        assert_eq!(entries.len(), CalendarRangeCache::CAPACITY);
        assert!(
            entries
                .iter()
                .any(|entry| entry.coverage == CalendarRangeCoverage::from_range(&first))
        );
        assert!(CalendarRangeCache::activate(&first, &snapshot, now).is_some());
    }

    #[test]
    fn cache_activation_requires_same_calendar_set_and_timezone() {
        let zone: Tz = "UTC".parse().unwrap();
        let first = range("2026-10-05", "2026-10-12", zone);
        let mut snapshot = snapshot_with_calendar();
        snapshot.calendar_coverage = Some(CalendarRangeCoverage::from_range(&first));
        snapshot.calendar_range_entries = Some(vec![super::CalendarRangeCacheEntry {
            coverage: CalendarRangeCoverage::from_range(&first),
            calendar_ids: vec!["c".to_owned()],
            events: Vec::new(),
            fetched_at: utc("2026-10-05T12:00:00Z"),
            last_used_at: utc("2026-10-05T12:00:00Z"),
        }]);
        let mut changed = snapshot.clone();
        changed.calendars.push(CalendarInfo {
            id: "other".to_owned(),
            title: "Other".to_owned(),
            access_role: "reader".to_owned(),
            time_zone_id: None,
            color_hex: None,
            default_reminders: None,
        });
        assert!(
            CalendarRangeCache::activate(&first, &changed, utc("2026-10-05T12:00:00Z")).is_none()
        );

        let other_zone: Tz = "America/New_York".parse().unwrap();
        let mismatched = CalendarDateRange {
            start: first.start,
            end_exclusive: first.end_exclusive,
            time_zone: other_zone,
        };
        assert!(
            CalendarRangeCache::activate(&mismatched, &snapshot, utc("2026-10-05T12:00:00Z"))
                .is_none()
        );
    }

    #[test]
    fn legacy_snapshot_without_range_entries_adapts_single_coverage() {
        let zone: Tz = "UTC".parse().unwrap();
        let first = range("2026-10-05", "2026-10-12", zone);
        let now = utc("2026-10-05T12:00:00Z");
        let expected = event(
            r#"{"id":"a","summary":"Legacy","start":{"date":"2026-10-06"},"end":{"date":"2026-10-07"}}"#,
            "c",
        );
        let mut legacy = snapshot_with_calendar();
        legacy.events = vec![expected.clone()];
        legacy.fetched_at = now;
        legacy.calendar_coverage = Some(CalendarRangeCoverage::from_range(&first));
        legacy.calendar_fetched_at = Some(now);
        legacy.calendar_range_entries = None;

        let encoded = serde_json::to_value(&legacy).unwrap();
        let mut old_object = encoded.as_object().unwrap().clone();
        old_object.remove("calendarRangeEntries");
        let decoded: WorkspaceSnapshot = serde_json::from_value(old_object.into()).unwrap();
        assert!(decoded.calendar_range_entries.is_none());
        let entries = CalendarRangeCache::entries(&decoded);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].events, vec![expected]);
        assert_eq!(entries[0].calendar_ids, vec!["c"]);
        assert_eq!(entries[0].last_used_at, now);
    }

    #[test]
    fn event_mutation_updates_each_overlapping_range_and_delete_removes_identity() {
        let zone: Tz = "UTC".parse().unwrap();
        let first = range("2026-10-05", "2026-10-12", zone);
        let second = range("2026-10-12", "2026-10-19", zone);
        let before = event(
            r#"{"id":"e","summary":"Before","start":{"date":"2026-10-06"},"end":{"date":"2026-10-07"}}"#,
            "c",
        );
        let moved = event(
            r#"{"id":"e","summary":"After","start":{"date":"2026-10-13"},"end":{"date":"2026-10-14"}}"#,
            "c",
        );
        let mut snapshot = snapshot_with_calendar();
        snapshot.calendar_coverage = Some(CalendarRangeCoverage::from_range(&first));
        snapshot.calendar_range_entries = Some(vec![
            super::CalendarRangeCacheEntry {
                coverage: CalendarRangeCoverage::from_range(&first),
                calendar_ids: vec!["c".to_owned()],
                events: vec![before],
                fetched_at: utc("2026-10-05T12:00:00Z"),
                last_used_at: utc("2026-10-05T12:00:00Z"),
            },
            super::CalendarRangeCacheEntry {
                coverage: CalendarRangeCoverage::from_range(&second),
                calendar_ids: vec!["c".to_owned()],
                events: Vec::new(),
                fetched_at: utc("2026-10-05T12:00:00Z"),
                last_used_at: utc("2026-10-05T12:00:00Z"),
            },
        ]);
        let identity = CalendarEventIdentity {
            calendar_id: "c".to_owned(),
            event_id: "e".to_owned(),
        };
        let updated = CalendarRangeCache::applying(Some(&moved), &identity, &snapshot);
        assert!(
            CalendarRangeCache::activate(&first, &updated, utc("2026-10-05T12:00:00Z"))
                .unwrap()
                .events
                .is_empty()
        );
        assert_eq!(
            CalendarRangeCache::activate(&second, &updated, utc("2026-10-05T12:00:00Z"))
                .unwrap()
                .events,
            vec![moved]
        );
        let deleted = CalendarRangeCache::applying(None, &identity, &updated);
        assert!(
            CalendarRangeCache::entries(&deleted)
                .iter()
                .all(|entry| entry.events.is_empty())
        );
    }

    #[test]
    fn timed_and_date_only_events_use_half_open_range_overlap() {
        let zone: Tz = "America/New_York".parse().unwrap();
        let first = range("2026-10-05", "2026-10-12", zone);
        let coverage = CalendarRangeCoverage::from_range(&first);
        let inside = event(
            r#"{"id":"timed","start":{"dateTime":"2026-10-05T00:30:00-04:00"},"end":{"dateTime":"2026-10-05T01:00:00-04:00"}}"#,
            "c",
        );
        let ending_at_start = event(
            r#"{"id":"edge","start":{"dateTime":"2026-10-04T23:00:00-04:00"},"end":{"dateTime":"2026-10-05T00:00:00-04:00"}}"#,
            "c",
        );
        let all_day = event(
            r#"{"id":"day","start":{"date":"2026-10-11"},"end":{"date":"2026-10-12"}}"#,
            "c",
        );
        assert!(CalendarRangeCache::event_overlaps(&inside, &coverage));
        assert!(!CalendarRangeCache::event_overlaps(
            &ending_at_start,
            &coverage
        ));
        assert!(CalendarRangeCache::event_overlaps(&all_day, &coverage));
    }

    #[test]
    fn neighbour_prefetch_is_bounded_retries_after_cooldown_and_skips_months() {
        let zone: Tz = "UTC".parse().unwrap();
        let visible = range("2026-10-05", "2026-10-12", zone);
        let following = range("2026-10-12", "2026-10-19", zone);
        let now = utc("2026-10-05T12:00:00Z");
        let calendars = snapshot_with_calendar().calendars;
        let snapshot = snapshot_with_calendar();
        let mut prefetch = super::CalendarNeighbourPrefetch::default();

        assert_eq!(
            prefetch.neighbours(&visible, &calendars, &snapshot, now, 2),
            vec![following.clone()]
        );
        assert!(
            prefetch
                .neighbours(&visible, &calendars, &snapshot, now, 2)
                .is_empty()
        );
        assert_eq!(
            prefetch.neighbours(
                &visible,
                &calendars,
                &snapshot,
                now + chrono::TimeDelta::seconds(61),
                2
            ),
            vec![following.clone()]
        );

        let cached =
            CalendarRangeCache::storing(Vec::new(), &following, &["c".to_owned()], now, &snapshot);
        assert!(
            prefetch
                .neighbours(
                    &visible,
                    &calendars,
                    &cached,
                    now + chrono::TimeDelta::seconds(122),
                    2
                )
                .is_empty()
        );

        let month = CalendarDatePolicy::range_containing(
            visible.start,
            CalendarPresentationMode::Month,
            zone,
            2,
        )
        .unwrap();
        assert!(
            prefetch
                .neighbours(&month, &calendars, &snapshot, now, 2)
                .is_empty()
        );
    }
}
