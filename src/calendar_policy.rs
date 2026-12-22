use crate::domain::{CalendarEvent, CalendarEventIdentity, DateOnly, GoogleTask};
use crate::task_policy::localized_case_insensitive_contains;
use chrono::{DateTime, Duration, LocalResult, TimeZone, Timelike, Utc};
use chrono_tz::{GapInfo, Tz};

/// Geometry shared by the calendar's week and day presentations.
pub struct CalendarGridLayout;

impl CalendarGridLayout {
    pub const MINIMUM_COLUMN_WIDTH: f64 = 220.0;
    pub const MINIMUM_WEEK_COLUMN_WIDTH: f64 = 160.0;
    pub const TIME_AXIS_WIDTH: f64 = 44.0;
    pub const HEADER_HEIGHT: f64 = 56.0;
    pub const POINTS_PER_MINUTE: f64 = 0.8;
    pub const DATE_ONLY_REGION_HEIGHT: f64 = 116.0;

    pub fn date_only_height(maximum_item_count: usize) -> f64 {
        if maximum_item_count == 0 {
            0.0
        } else {
            (24.0 + maximum_item_count as f64 * 38.0).min(Self::DATE_ONLY_REGION_HEIGHT)
        }
    }

    pub fn column_width(
        is_day_view: bool,
        available_width: f64,
        visible_day_count: usize,
        inter_column_spacing: f64,
    ) -> f64 {
        if is_day_view {
            (available_width - Self::TIME_AXIS_WIDTH - inter_column_spacing)
                .max(Self::MINIMUM_COLUMN_WIDTH)
        } else {
            let day_count = visible_day_count.max(1);
            let total_spacing = Self::TIME_AXIS_WIDTH + inter_column_spacing * day_count as f64;
            ((available_width - total_spacing) / day_count as f64)
                .max(Self::MINIMUM_WEEK_COLUMN_WIDTH)
        }
    }
}

impl Default for CalendarGridLayout {
    fn default() -> Self {
        Self
    }
}

/// Text budgets and vertical sizing for a timed event card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalendarTimedCardLayout {
    pub title_line_height: f64,
    pub time_line_height: f64,
    pub minimum_height: f64,
    pub two_line_threshold: f64,
    pub time_threshold: f64,
}

impl CalendarTimedCardLayout {
    pub const DEFAULT_MINIMUM_HEIGHT: f64 = 24.0;

    pub fn new(title_line_height: f64, time_line_height: f64) -> Self {
        let title_line_height = title_line_height.max(1.0);
        let time_line_height = time_line_height.max(1.0);
        Self {
            title_line_height,
            time_line_height,
            minimum_height: Self::DEFAULT_MINIMUM_HEIGHT.max(title_line_height + 6.0),
            two_line_threshold: 40.0_f64.max(title_line_height * 2.0 + 6.0),
            time_threshold: 56.0_f64.max(title_line_height * 2.0 + time_line_height + 8.0),
        }
    }

    pub fn display_height(duration_minutes: f64, minimum_height: f64) -> f64 {
        1.0_f64
            .max(minimum_height)
            .max(duration_minutes * CalendarGridLayout::POINTS_PER_MINUTE)
    }

    pub fn bottom_padding(minimum_height: f64) -> f64 {
        22.0_f64.max(minimum_height)
    }

    pub fn content_budget(self, height: f64) -> (usize, bool) {
        (
            if height >= self.two_line_threshold {
                2
            } else {
                1
            },
            height >= self.time_threshold,
        )
    }
}

impl Default for CalendarTimedCardLayout {
    fn default() -> Self {
        Self::new(16.0, 14.0)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CalendarDayInterval {
    pub start: DateTime<Utc>,
    pub end_exclusive: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalendarHourMark {
    pub id: usize,
    pub local_hour: u32,
    pub offset_minutes: f64,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalendarTimedPlacement {
    pub identity: CalendarEventIdentity,
    pub start_offset_minutes: f64,
    pub duration_minutes: f64,
    pub lane_index: usize,
    pub lane_count: usize,
}

#[derive(Clone)]
struct TimedInterval {
    identity: CalendarEventIdentity,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    lane_end: DateTime<Utc>,
}

pub struct CalendarTimeGridLayout;

impl CalendarTimeGridLayout {
    /// Returns actual UTC boundaries for a local civil date. A DST day may be
    /// 23 or 25 hours; a date skipped by a timezone transition has no interval.
    pub fn day_interval(date: DateOnly, time_zone: Tz) -> Option<CalendarDayInterval> {
        let start = start_of_local_day(date, time_zone)?;
        let mut next_date = date.checked_add_days(1)?;
        let end_exclusive = loop {
            if let Some(next_start) = start_of_local_day(next_date, time_zone) {
                break next_start;
            }
            // Some zones skip an entire civil date. Advancing one calendar
            // day from the preceding date must land on the next real boundary.
            next_date = next_date.checked_add_days(1)?;
        };
        (start < end_exclusive).then_some(CalendarDayInterval {
            start,
            end_exclusive,
        })
    }

    /// Parses an IANA timezone and returns a local day interval, or `None` for
    /// an unknown zone, an unrepresentable edge date, or a skipped civil date.
    pub fn day_interval_in_zone(date: DateOnly, time_zone_id: &str) -> Option<CalendarDayInterval> {
        let time_zone = time_zone_id.parse::<Tz>().ok()?;
        Self::day_interval(date, time_zone)
    }

    pub fn hour_marks(interval: &CalendarDayInterval, time_zone: Tz) -> Vec<CalendarHourMark> {
        let mut dates = Vec::new();
        let mut current = interval.start;
        while current < interval.end_exclusive {
            dates.push(current);
            current += Duration::hours(1);
        }

        let labels: Vec<String> = dates
            .iter()
            .map(|date| date.with_timezone(&time_zone).format("%H:%M").to_string())
            .collect();
        let duplicate_counts =
            labels
                .iter()
                .fold(std::collections::HashMap::new(), |mut counts, label| {
                    *counts.entry(label.as_str()).or_insert(0usize) += 1;
                    counts
                });

        dates
            .into_iter()
            .enumerate()
            .map(|(index, date)| {
                let local = date.with_timezone(&time_zone);
                let base = &labels[index];
                let label = if duplicate_counts
                    .get(base.as_str())
                    .copied()
                    .unwrap_or_default()
                    > 1
                {
                    format!("{base} {}", local.format("%Z"))
                } else {
                    base.clone()
                };
                CalendarHourMark {
                    id: index,
                    local_hour: local.hour(),
                    offset_minutes: (date - interval.start).num_milliseconds() as f64 / 60_000.0,
                    label,
                }
            })
            .collect()
    }

    pub fn all_day_events(events: &[CalendarEvent], day: DateOnly) -> Vec<CalendarEvent> {
        let mut visible: Vec<_> = events
            .iter()
            .filter(|event| {
                event.is_all_day()
                    && event.start.date_only.is_some_and(|start| day >= start)
                    && event
                        .end
                        .date_only
                        .is_some_and(|end_exclusive| day < end_exclusive)
            })
            .cloned()
            .collect();
        visible.sort_by(|left, right| {
            left.start
                .date_only
                .cmp(&right.start.date_only)
                .then_with(|| {
                    event_stable_key(&left.identity()).cmp(&event_stable_key(&right.identity()))
                })
        });
        visible
    }

    pub fn date_only_tasks(tasks: &[GoogleTask], day: DateOnly) -> Vec<GoogleTask> {
        let mut visible: Vec<_> = tasks
            .iter()
            .filter(|task| !task.deleted && task.due == Some(day))
            .cloned()
            .collect();
        visible.sort_by(|left, right| left.id.cmp(&right.id));
        visible
    }

    pub fn undated_tasks(
        tasks: &[GoogleTask],
        selected_task_list_id: Option<&str>,
        search_text: &str,
    ) -> Vec<GoogleTask> {
        let mut visible: Vec<_> = tasks
            .iter()
            .filter(|task| {
                !task.deleted
                    && task.due.is_none()
                    && selected_task_list_id.is_none_or(|id| task.task_list_id == id)
                    && localized_case_insensitive_contains(&task.title, search_text)
            })
            .cloned()
            .collect();
        visible.sort_by(|left, right| left.id.cmp(&right.id));
        visible
    }

    pub fn timed_placements(
        events: &[CalendarEvent],
        day: DateOnly,
        time_zone: Tz,
        minimum_event_height: f64,
    ) -> Vec<CalendarTimedPlacement> {
        let Some(interval) = Self::day_interval(day, time_zone) else {
            return Vec::new();
        };

        let minimum_height = CalendarTimedCardLayout::display_height(0.0, minimum_event_height);
        let intervals = events
            .iter()
            .filter_map(|event| {
                if event.is_all_day() {
                    return None;
                }
                let start = event.start.instant?.with_timezone(&Utc);
                let end = event.end.instant?.with_timezone(&Utc);
                if start >= end {
                    return None;
                }
                let clipped_start = start.max(interval.start);
                let clipped_end = end.min(interval.end_exclusive);
                if clipped_start >= clipped_end {
                    return None;
                }
                let min_lane_end = clipped_start
                    + Duration::milliseconds(
                        (minimum_height / CalendarGridLayout::POINTS_PER_MINUTE * 60_000.0).ceil()
                            as i64,
                    );
                Some(TimedInterval {
                    identity: event.identity(),
                    start: clipped_start,
                    end: clipped_end,
                    lane_end: clipped_end.max(min_lane_end).min(interval.end_exclusive),
                })
            })
            .collect::<Vec<_>>();
        let mut intervals = intervals;
        intervals.sort_by(|left, right| {
            left.start
                .cmp(&right.start)
                .then_with(|| left.end.cmp(&right.end))
                .then_with(|| {
                    event_stable_key(&left.identity).cmp(&event_stable_key(&right.identity))
                })
        });

        let mut clusters: Vec<Vec<TimedInterval>> = Vec::new();
        let mut current = Vec::new();
        let mut cluster_end: Option<DateTime<Utc>> = None;
        for item in intervals {
            if cluster_end.is_some_and(|end| item.start >= end) {
                clusters.push(std::mem::take(&mut current));
                cluster_end = None;
            }
            cluster_end = Some(cluster_end.map_or(item.lane_end, |end| end.max(item.lane_end)));
            current.push(item);
        }
        if !current.is_empty() {
            clusters.push(current);
        }

        let mut placements = Vec::new();
        for cluster in clusters {
            let mut lane_ends: Vec<DateTime<Utc>> = Vec::new();
            let mut assignments = Vec::with_capacity(cluster.len());
            for item in cluster {
                let lane = if let Some(lane) = lane_ends.iter().position(|end| *end <= item.start) {
                    lane_ends[lane] = item.lane_end;
                    lane
                } else {
                    let lane = lane_ends.len();
                    lane_ends.push(item.lane_end);
                    lane
                };
                assignments.push((item, lane));
            }
            let lane_count = lane_ends.len().max(1);
            placements.extend(assignments.into_iter().map(|(item, lane_index)| {
                CalendarTimedPlacement {
                    identity: item.identity,
                    start_offset_minutes: (item.start - interval.start).num_milliseconds() as f64
                        / 60_000.0,
                    duration_minutes: (item.end - item.start).num_milliseconds() as f64 / 60_000.0,
                    lane_index,
                    lane_count,
                }
            }));
        }
        placements.sort_by(|left, right| {
            left.start_offset_minutes
                .total_cmp(&right.start_offset_minutes)
                .then_with(|| {
                    event_stable_key(&left.identity).cmp(&event_stable_key(&right.identity))
                })
        });
        placements
    }
}

fn start_of_local_day(date: DateOnly, time_zone: Tz) -> Option<DateTime<Utc>> {
    let local_midnight = date.as_naive_date().and_hms_opt(0, 0, 0)?;
    let local_start = match time_zone.from_local_datetime(&local_midnight) {
        LocalResult::Single(datetime) => datetime,
        LocalResult::Ambiguous(first, second) => {
            if first.timestamp_micros() <= second.timestamp_micros() {
                first
            } else {
                second
            }
        }
        LocalResult::None => GapInfo::new(&local_midnight, &time_zone)?.end?,
    };
    Some(local_start.with_timezone(&Utc))
}

fn event_stable_key(identity: &CalendarEventIdentity) -> String {
    format!(
        "{}:{}{}:{}",
        identity.calendar_id.len(),
        identity.calendar_id,
        identity.event_id.len(),
        identity.event_id
    )
}

#[cfg(test)]
mod tests {
    use super::{
        CalendarGridLayout, CalendarTimeGridLayout, CalendarTimedCardLayout, start_of_local_day,
    };
    use crate::domain::{CalendarEvent, DateOnly, EventTime, GoogleTask};
    use chrono::{DateTime, FixedOffset, Timelike};
    use chrono_tz::Tz;

    fn date(value: &str) -> DateOnly {
        value.parse().unwrap()
    }

    fn event(id: &str, calendar_id: &str, start: &str, end: &str) -> CalendarEvent {
        CalendarEvent {
            id: id.into(),
            calendar_id: calendar_id.into(),
            title: format!("Synthetic {id}"),
            color_id: None,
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
                instant: Some(DateTime::<FixedOffset>::parse_from_rfc3339(raw).unwrap()),
                date_only: None,
                time_zone_id: None,
            }
        }
    }

    fn task(
        id: &str,
        due: Option<&str>,
        deleted: bool,
        completed: bool,
        list: &str,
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

    #[test]
    fn grid_geometry_and_card_budgets_match_swift_thresholds() {
        assert_eq!(CalendarGridLayout::date_only_height(0), 0.0);
        assert_eq!(CalendarGridLayout::date_only_height(1), 62.0);
        assert_eq!(CalendarGridLayout::date_only_height(20), 116.0);
        assert_eq!(
            CalendarGridLayout::column_width(false, 1584.0, 7, 10.0),
            210.0
        );
        assert_eq!(
            CalendarGridLayout::column_width(true, 760.0, 7, 10.0),
            706.0
        );
        assert_eq!(CalendarGridLayout::column_width(false, 1.0, 0, 10.0), 160.0);

        let policy = CalendarTimedCardLayout::default();
        assert_eq!(policy.minimum_height, 24.0);
        assert_eq!(policy.content_budget(39.0), (1, false));
        assert_eq!(policy.content_budget(40.0), (2, false));
        assert_eq!(policy.content_budget(56.0), (2, true));
        let grown = CalendarTimedCardLayout::new(28.0, 24.0);
        assert_eq!(grown.minimum_height, 34.0);
        assert_eq!(grown.two_line_threshold, 62.0);
        assert_eq!(grown.time_threshold, 88.0);
        assert_eq!(CalendarTimedCardLayout::display_height(120.0, 24.0), 96.0);
        assert_eq!(CalendarTimedCardLayout::bottom_padding(24.0), 24.0);
    }

    #[test]
    fn local_day_intervals_and_hour_marks_cover_dst_and_skipped_dates() {
        let new_york: Tz = "America/New_York".parse().unwrap();
        let spring = CalendarTimeGridLayout::day_interval(date("2026-03-08"), new_york).unwrap();
        let fall = CalendarTimeGridLayout::day_interval(date("2026-11-01"), new_york).unwrap();
        assert_eq!((spring.end_exclusive - spring.start).num_hours(), 23);
        assert_eq!((fall.end_exclusive - fall.start).num_hours(), 25);
        let spring_marks = CalendarTimeGridLayout::hour_marks(&spring, new_york);
        assert_eq!(spring_marks.len(), 23);
        assert!(!spring_marks.iter().any(|mark| mark.local_hour == 2));
        let fall_marks = CalendarTimeGridLayout::hour_marks(&fall, new_york);
        assert_eq!(fall_marks.len(), 25);
        let repeated: Vec<_> = fall_marks
            .iter()
            .filter(|mark| mark.local_hour == 1)
            .collect();
        assert_eq!(repeated.len(), 2);
        assert_ne!(repeated[0].label, repeated[1].label);

        let sao_paulo: Tz = "America/Sao_Paulo".parse().unwrap();
        let midnight_gap =
            CalendarTimeGridLayout::day_interval(date("2018-11-04"), sao_paulo).unwrap();
        assert_eq!(midnight_gap.start.with_timezone(&sao_paulo).hour(), 1);
        let apia: Tz = "Pacific/Apia".parse().unwrap();
        assert_eq!(
            start_of_local_day(date("2011-12-30"), apia)
                .unwrap()
                .with_timezone(&apia)
                .date_naive()
                .to_string(),
            "2011-12-31"
        );
        let day_before_skip =
            CalendarTimeGridLayout::day_interval(date("2011-12-29"), apia).unwrap();
        assert_eq!(
            (day_before_skip.end_exclusive - day_before_skip.start).num_hours(),
            24
        );
        assert!(CalendarTimeGridLayout::day_interval(date("2011-12-30"), apia).is_none());
        assert!(
            CalendarTimeGridLayout::day_interval_in_zone(date("2026-10-01"), "Mars/Olympus_Mons")
                .is_none()
        );
    }

    #[test]
    fn all_day_and_task_projections_respect_exclusive_dates_and_scopes() {
        let day = date("2026-10-02");
        let all_day = event("multi", "calendar-b", "2026-10-01", "2026-10-03");
        let same_id_other_calendar = event("multi", "calendar-a", "2026-10-01", "2026-10-03");
        assert_eq!(
            CalendarTimeGridLayout::all_day_events(
                &[all_day.clone(), same_id_other_calendar.clone()],
                day
            )
            .iter()
            .map(|event| event.calendar_id.as_str())
            .collect::<Vec<_>>(),
            vec!["calendar-a", "calendar-b"]
        );
        assert!(CalendarTimeGridLayout::all_day_events(&[all_day], date("2026-10-03")).is_empty());

        let tasks = [
            task("b", Some("2026-10-02"), false, false, "a", "Due today"),
            task("a", Some("2026-10-02"), true, false, "a", "Deleted"),
            task("c", None, false, true, "a", "Ёлка café task 2 🎁"),
            task("d", None, false, false, "b", "Timeless future"),
        ];
        assert_eq!(
            CalendarTimeGridLayout::date_only_tasks(&tasks, day)[0].id,
            "b"
        );
        for query in ["ёлКА", "CAFÉ", "🎁"] {
            let undated = CalendarTimeGridLayout::undated_tasks(&tasks, Some("a"), query);
            assert_eq!(
                undated
                    .iter()
                    .map(|task| task.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["c"],
                "query {query:?} should use Foundation locale matching"
            );
            assert!(
                undated[0].completed,
                "the Swift calendar region includes completed undated tasks"
            );
        }
    }

    #[test]
    fn timed_placements_clip_cross_midnight_events_and_keep_overlap_lanes_deterministic() {
        let zone: Tz = "America/New_York".parse().unwrap();
        let events = [
            event(
                "b",
                "calendar-b",
                "2026-10-01T09:30:00-04:00",
                "2026-10-01T10:30:00-04:00",
            ),
            event(
                "a",
                "calendar-a",
                "2026-09-30T23:30:00-04:00",
                "2026-10-01T00:30:00-04:00",
            ),
            event(
                "first",
                "calendar-a",
                "2026-10-01T09:00:00-04:00",
                "2026-10-01T10:00:00-04:00",
            ),
        ];
        let placements =
            CalendarTimeGridLayout::timed_placements(&events, date("2026-10-01"), zone, 24.0);
        let by_id = |calendar_id: &str, event_id: &str| {
            placements
                .iter()
                .find(|placement| {
                    placement.identity.calendar_id == calendar_id
                        && placement.identity.event_id == event_id
                })
                .unwrap()
        };
        let first = by_id("calendar-a", "first");
        let overlap = by_id("calendar-b", "b");
        let overnight = placements
            .iter()
            .find(|placement| placement.start_offset_minutes == 0.0)
            .unwrap();
        assert_eq!(first.start_offset_minutes, 540.0);
        assert_eq!(first.duration_minutes, 60.0);
        assert_eq!(first.lane_count, 2);
        assert_ne!(first.lane_index, overlap.lane_index);
        assert_eq!(overnight.duration_minutes, 30.0);

        let reversed = events.iter().cloned().rev().collect::<Vec<_>>();
        assert_eq!(
            placements,
            CalendarTimeGridLayout::timed_placements(&reversed, date("2026-10-01"), zone, 24.0)
        );

        let near = [
            event(
                "first",
                "a",
                "2026-10-01T10:00:00-04:00",
                "2026-10-01T10:05:00-04:00",
            ),
            event(
                "second",
                "b",
                "2026-10-01T10:30:00-04:00",
                "2026-10-01T10:35:00-04:00",
            ),
        ];
        let default_size =
            CalendarTimeGridLayout::timed_placements(&near, date("2026-10-01"), zone, 24.0);
        let larger_size =
            CalendarTimeGridLayout::timed_placements(&near, date("2026-10-01"), zone, 32.0);
        assert_eq!(default_size[0].lane_index, default_size[1].lane_index);
        assert_ne!(larger_size[0].lane_index, larger_size[1].lane_index);
    }

    #[test]
    fn dense_overlap_keeps_every_composite_identity_and_is_permutation_stable() {
        let zone: Tz = "UTC".parse().unwrap();
        let events: Vec<_> = (0..1_024)
            .map(|index| {
                event(
                    &format!("stress-{index}"),
                    "stress-calendar",
                    "2026-06-01T09:00:00Z",
                    "2026-06-01T10:00:00Z",
                )
            })
            .collect();
        let first =
            CalendarTimeGridLayout::timed_placements(&events, date("2026-06-01"), zone, 24.0);
        let reversed: Vec<_> = events.iter().cloned().rev().collect();
        let second =
            CalendarTimeGridLayout::timed_placements(&reversed, date("2026-06-01"), zone, 24.0);
        assert_eq!(first, second);
        assert_eq!(first.len(), events.len());
        assert_eq!(
            first
                .iter()
                .map(|item| &item.identity)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            events.len()
        );
        assert!(first.iter().all(|item| item.lane_count == events.len()));
    }
}
