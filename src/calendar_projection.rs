use crate::calendar_policy::{CalendarGridLayout, CalendarTimeGridLayout, CalendarTimedPlacement};
use crate::calendar_ranges::{CalendarDatePolicy, CalendarDateRange};
use crate::domain::{CalendarEvent, DateOnly, GoogleTask};
use crate::task_policy::localized_case_insensitive_contains;
use chrono::{DateTime, Datelike, Duration, FixedOffset, Utc};
use chrono_tz::Tz;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CalendarContentState {
    HasContent,
    EmptyRange,
    UnknownRange,
    NoResults,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CalendarDayContent {
    pub day_start: DateTime<Utc>,
    pub date: DateOnly,
    pub events: Vec<CalendarEvent>,
    pub tasks: Vec<GoogleTask>,
    pub all_day_event_count: usize,
}

impl CalendarDayContent {
    /// Computes the visible timed-event lanes for this local day on demand.
    pub fn timed_placements(
        &self,
        time_zone: Tz,
        minimum_event_height: f64,
    ) -> Vec<CalendarTimedPlacement> {
        CalendarTimeGridLayout::timed_placements(
            &self.events,
            self.date,
            time_zone,
            minimum_event_height,
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalendarWorkspaceProjection {
    pub days: Vec<CalendarDayContent>,
    pub undated_tasks: Vec<GoogleTask>,
    pub shared_date_only_height: f64,
}

impl CalendarWorkspaceProjection {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        range: &CalendarDateRange,
        is_day_view: bool,
        events: &[CalendarEvent],
        tasks: &[GoogleTask],
        visible_calendar_ids: Option<&HashSet<String>>,
        selected_task_list_id: Option<&str>,
        search_text: &str,
    ) -> Option<Self> {
        let day_starts = if is_day_view {
            vec![range.start]
        } else {
            CalendarDatePolicy::days(range)?
        };
        let displayed_days: Vec<_> = day_starts
            .into_iter()
            .map(|day_start| {
                let local = day_start.with_timezone(&range.time_zone).date_naive();
                DateOnly::from_ymd(local.year(), local.month(), local.day())
                    .map(|date| (day_start, date))
            })
            .collect::<Option<_>>()?;
        let displayed_dates: HashSet<_> = displayed_days.iter().map(|(_, date)| *date).collect();
        let event_spans: Vec<_> = events
            .iter()
            .filter(|event| {
                visible_calendar_ids.is_none_or(|ids| ids.contains(&event.calendar_id))
                    && title_matches(&event.title, search_text)
            })
            .filter_map(|event| {
                event_span(event, range.time_zone).map(|(start, last)| (event, start, last))
            })
            .collect();

        let mut tasks_by_date: HashMap<DateOnly, Vec<GoogleTask>> = HashMap::new();
        let mut undated_tasks = Vec::new();
        for task in tasks {
            if task.deleted
                || selected_task_list_id.is_some_and(|id| task.task_list_id != id)
                || !title_matches(&task.title, search_text)
            {
                continue;
            }
            match task.due {
                Some(date) if displayed_dates.contains(&date) => {
                    tasks_by_date.entry(date).or_default().push(task.clone());
                }
                Some(_) => {}
                None => undated_tasks.push(task.clone()),
            }
        }
        undated_tasks.sort_by(|left, right| left.id.cmp(&right.id));

        let days: Vec<_> = displayed_days
            .into_iter()
            .map(|(day_start, date)| {
                let visible_events: Vec<_> = event_spans
                    .iter()
                    .filter(|(_, start, last)| date >= *start && date <= *last)
                    .map(|(event, _, _)| (*event).clone())
                    .collect();
                let all_day_event_count = visible_events
                    .iter()
                    .filter(|event| event.is_all_day())
                    .count();
                CalendarDayContent {
                    day_start,
                    date,
                    events: visible_events,
                    tasks: tasks_by_date.remove(&date).unwrap_or_default(),
                    all_day_event_count,
                }
            })
            .collect();

        let maximum_date_only_item_count = days
            .iter()
            .map(|day| day.all_day_event_count + day.tasks.len())
            .max()
            .unwrap_or_default();
        Some(Self {
            days,
            undated_tasks,
            shared_date_only_height: CalendarGridLayout::date_only_height(
                maximum_date_only_item_count,
            ),
        })
    }

    pub fn content_state(&self, range_covered: bool, has_search: bool) -> CalendarContentState {
        let is_empty = self.undated_tasks.is_empty()
            && self
                .days
                .iter()
                .all(|day| day.events.is_empty() && day.tasks.is_empty());
        if !is_empty {
            CalendarContentState::HasContent
        } else if !range_covered {
            CalendarContentState::UnknownRange
        } else if has_search {
            CalendarContentState::NoResults
        } else {
            CalendarContentState::EmptyRange
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ProjectionKey {
    range: CalendarDateRange,
    is_day_view: bool,
    visible_calendar_ids: Option<HashSet<String>>,
    selected_task_list_id: Option<String>,
    search_text: String,
}

/// Reuses a projection until its query changes or the caller invalidates it
/// after replacing the source snapshot.
#[derive(Default)]
pub struct CalendarProjectionCache {
    cached: Option<(ProjectionKey, CalendarWorkspaceProjection)>,
    build_count: usize,
}

impl CalendarProjectionCache {
    pub fn invalidate(&mut self) {
        self.cached = None;
    }

    pub fn build_count(&self) -> usize {
        self.build_count
    }

    #[allow(clippy::too_many_arguments)]
    pub fn value(
        &mut self,
        range: &CalendarDateRange,
        is_day_view: bool,
        events: &[CalendarEvent],
        tasks: &[GoogleTask],
        visible_calendar_ids: Option<&HashSet<String>>,
        selected_task_list_id: Option<&str>,
        search_text: &str,
    ) -> Option<&CalendarWorkspaceProjection> {
        let key = ProjectionKey {
            range: range.clone(),
            is_day_view,
            visible_calendar_ids: visible_calendar_ids.cloned(),
            selected_task_list_id: selected_task_list_id.map(str::to_owned),
            search_text: search_text.to_owned(),
        };
        let is_cached = self
            .cached
            .as_ref()
            .is_some_and(|(cached_key, _)| *cached_key == key);
        if is_cached {
            return self.cached.as_ref().map(|(_, projection)| projection);
        }

        let projection = CalendarWorkspaceProjection::new(
            range,
            is_day_view,
            events,
            tasks,
            visible_calendar_ids,
            selected_task_list_id,
            search_text,
        )?;
        self.build_count += 1;
        self.cached = Some((key, projection));
        self.cached.as_ref().map(|(_, projection)| projection)
    }
}

fn title_matches(title: &str, query: &str) -> bool {
    localized_case_insensitive_contains(title, query)
}

fn event_span(event: &CalendarEvent, time_zone: Tz) -> Option<(DateOnly, DateOnly)> {
    if event.is_all_day() {
        let start = event.start.date_only?;
        let end_exclusive = event.end.date_only?;
        return Some((start, end_exclusive.checked_add_days(-1)?));
    }

    let start = local_date(event.start.instant.as_ref()?, time_zone)?;
    // Keep the existing Swift projection's inclusive end-day rule exactly:
    // an event ending at midnight belongs only to the day before midnight.
    let last = local_date(
        &event
            .end
            .instant
            .as_ref()?
            .checked_sub_signed(Duration::seconds(1))?,
        time_zone,
    )?;
    Some((start, last))
}

fn local_date(instant: &DateTime<FixedOffset>, time_zone: Tz) -> Option<DateOnly> {
    let date = instant.with_timezone(&time_zone).date_naive();
    DateOnly::from_ymd(date.year(), date.month(), date.day())
}

#[cfg(test)]
mod tests {
    use super::{CalendarContentState, CalendarProjectionCache, CalendarWorkspaceProjection};
    use crate::calendar_ranges::{CalendarDatePolicy, CalendarPresentationMode};
    use crate::domain::{CalendarEvent, DateOnly, EventTime, GoogleTask};
    use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone, Utc};
    use chrono_tz::Tz;
    use std::collections::HashSet;

    fn date(value: &str) -> DateOnly {
        value.parse().unwrap()
    }

    fn instant(value: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(value).unwrap()
    }

    fn event(id: &str, calendar_id: &str, start: &str, end: &str) -> CalendarEvent {
        CalendarEvent {
            id: id.into(),
            calendar_id: calendar_id.into(),
            color_id: None,
            title: format!("Needle synthetic {id}"),
            start: event_time(start),
            end: event_time(end),
            recurring: false,
            status: None,
            reminders: None,
            declined_by_current_user: None,
            location: None,
        }
    }

    fn event_time(raw: &str) -> EventTime {
        if raw.len() == 10 {
            EventTime {
                raw_value: raw.into(),
                instant: None,
                date_only: Some(date(raw)),
                time_zone_id: None,
            }
        } else {
            EventTime {
                raw_value: raw.into(),
                instant: Some(instant(raw)),
                date_only: None,
                time_zone_id: None,
            }
        }
    }

    fn task(
        id: &str,
        list: &str,
        due: Option<&str>,
        completed: bool,
        deleted: bool,
        title: &str,
    ) -> GoogleTask {
        GoogleTask {
            id: id.into(),
            task_list_id: list.into(),
            title: title.into(),
            notes: None,
            due: due.map(date),
            completed,
            deleted,
            updated: None,
            position: None,
            parent: None,
        }
    }

    fn range(
        input: &str,
        zone: Tz,
        mode: CalendarPresentationMode,
        first_weekday: u32,
    ) -> crate::calendar_ranges::CalendarDateRange {
        let local =
            NaiveDateTime::parse_from_str(&format!("{input}T12:00:00"), "%Y-%m-%dT%H:%M:%S")
                .unwrap();
        let instant = zone
            .from_local_datetime(&local)
            .single()
            .unwrap()
            .with_timezone(&Utc);
        CalendarDatePolicy::range_containing(instant, mode, zone, first_weekday).unwrap()
    }

    #[test]
    fn projection_keeps_local_day_end_all_day_and_completed_task_semantics() {
        let zone: Tz = "America/Los_Angeles".parse().unwrap();
        let visible_range = range("2026-03-08", zone, CalendarPresentationMode::Week, 1);
        let timed = event(
            "midnight",
            "c",
            "2026-03-08T08:00:00Z",
            "2026-03-09T07:00:00Z",
        );
        let all_day = event("all-day", "c", "2026-03-08", "2026-03-10");
        let hidden = event("hidden", "other", "2026-03-08", "2026-03-09");
        let dated = task("dated", "l", Some("2026-03-08"), true, false, "Needle task");
        let undated = task("undated", "l", None, false, false, "Needle timeless");
        let deleted = task("deleted", "l", None, false, true, "Needle deleted");
        let other_list = task("other", "other-list", None, false, false, "Needle other");
        let visible = HashSet::from(["c".to_owned()]);

        let projection = CalendarWorkspaceProjection::new(
            &visible_range,
            false,
            &[timed.clone(), all_day.clone(), hidden],
            &[dated.clone(), undated.clone(), deleted, other_list],
            Some(&visible),
            Some("l"),
            "needle",
        )
        .unwrap();

        assert_eq!(projection.days.len(), 7);
        assert_eq!(projection.days[0].date, date("2026-03-08"));
        assert_eq!(projection.days[0].events, [timed.clone(), all_day.clone()]);
        assert_eq!(projection.days[1].events, [all_day]);
        assert!(projection.days[2].events.is_empty());
        assert_eq!(
            projection.days[0].tasks.as_slice(),
            std::slice::from_ref(&dated)
        );
        assert_eq!(projection.undated_tasks, [undated]);
        assert_eq!(projection.shared_date_only_height, 100.0);
        assert_eq!(
            projection.days[0].timed_placements(zone, 24.0)[0].duration_minutes,
            1_380.0
        );
        assert_eq!(
            projection.content_state(false, true),
            CalendarContentState::HasContent
        );
    }

    #[test]
    fn projection_applies_search_scope_and_distinguishes_empty_unknown_and_no_results() {
        let zone: Tz = "America/Los_Angeles".parse().unwrap();
        let visible_range = range("2026-03-08", zone, CalendarPresentationMode::Day, 2);
        let event = event("visible", "c", "2026-03-08", "2026-03-09");
        let task = task("task", "l", Some("2026-03-08"), false, false, "Needle task");
        let calendars = HashSet::from(["c".to_owned()]);

        let hidden = CalendarWorkspaceProjection::new(
            &visible_range,
            true,
            std::slice::from_ref(&event),
            std::slice::from_ref(&task),
            Some(&HashSet::new()),
            Some("different-list"),
            "needle",
        )
        .unwrap();
        assert_eq!(hidden.days.len(), 1);
        assert_eq!(
            hidden.content_state(false, true),
            CalendarContentState::UnknownRange
        );
        assert_eq!(
            hidden.content_state(true, true),
            CalendarContentState::NoResults
        );
        assert_eq!(
            hidden.content_state(true, false),
            CalendarContentState::EmptyRange
        );

        let filtered = CalendarWorkspaceProjection::new(
            &visible_range,
            true,
            &[event],
            &[task],
            Some(&calendars),
            Some("different-list"),
            "needle",
        )
        .unwrap();
        assert!(filtered.days[0].tasks.is_empty());
        assert_eq!(
            filtered.content_state(false, true),
            CalendarContentState::HasContent
        );
    }

    #[test]
    fn projection_search_uses_localized_case_insensitive_matching_for_events_and_tasks() {
        let zone: Tz = "UTC".parse().unwrap();
        let visible_range = range("2026-10-02", zone, CalendarPresentationMode::Day, 2);
        let mut event = event("unicode-event", "c", "2026-10-02", "2026-10-03");
        event.title = "Ёлка café task 2 🎁".to_owned();
        let task = task(
            "unicode-task",
            "l",
            Some("2026-10-02"),
            false,
            false,
            "Ёлка café task 2 🎁",
        );

        for query in ["ёлКА", "CAFÉ", "🎁"] {
            let projection = CalendarWorkspaceProjection::new(
                &visible_range,
                true,
                std::slice::from_ref(&event),
                std::slice::from_ref(&task),
                None,
                None,
                query,
            )
            .unwrap();
            assert_eq!(
                projection.days[0].events,
                [event.clone()],
                "query {query:?}"
            );
            assert_eq!(
                projection.days[0].tasks.as_slice(),
                std::slice::from_ref(&task),
                "query {query:?}"
            );
        }
    }

    #[test]
    fn projection_cache_reuses_queries_and_requires_invalidation_for_snapshot_changes() {
        let zone: Tz = "UTC".parse().unwrap();
        let visible_range = range("2026-10-01", zone, CalendarPresentationMode::Week, 2);
        let cached_event = event("event", "c", "2026-10-01", "2026-10-02");
        let changed_event = event("changed", "c", "2026-10-01", "2026-10-02");
        let mut cache = CalendarProjectionCache::default();

        assert_eq!(
            cache
                .value(
                    &visible_range,
                    false,
                    std::slice::from_ref(&cached_event),
                    &[],
                    None,
                    None,
                    "",
                )
                .unwrap()
                .days
                .iter()
                .find(|day| day.date == date("2026-10-01"))
                .unwrap()
                .events[0]
                .id,
            "event"
        );
        assert_eq!(cache.build_count(), 1);
        assert_eq!(
            cache
                .value(
                    &visible_range,
                    false,
                    std::slice::from_ref(&changed_event),
                    &[],
                    None,
                    None,
                    "",
                )
                .unwrap()
                .days
                .iter()
                .find(|day| day.date == date("2026-10-01"))
                .unwrap()
                .events[0]
                .id,
            "event",
            "a changed source snapshot requires explicit invalidation"
        );
        assert_eq!(cache.build_count(), 1);

        assert_eq!(
            cache
                .value(
                    &visible_range,
                    false,
                    &[changed_event],
                    &[],
                    None,
                    None,
                    "changed",
                )
                .unwrap()
                .days
                .iter()
                .find(|day| day.date == date("2026-10-01"))
                .unwrap()
                .events[0]
                .id,
            "changed",
            "query changes rebuild the projection"
        );
        assert_eq!(cache.build_count(), 2);

        cache.invalidate();
        assert_eq!(
            cache
                .value(&visible_range, false, &[cached_event], &[], None, None, "",)
                .unwrap()
                .days
                .iter()
                .find(|day| day.date == date("2026-10-01"))
                .unwrap()
                .events[0]
                .id,
            "event"
        );
        assert_eq!(cache.build_count(), 3);
    }
}
