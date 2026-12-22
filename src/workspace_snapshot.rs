use crate::calendar_ranges::CalendarDateRange;
use crate::domain::{CalendarEvent, CalendarInfo, GoogleTask, TaskList};
use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use serde::de::DeserializeOwned;
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// A half-open calendar interval that has been fetched from Google Calendar.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CalendarRangeCoverage {
    #[serde(with = "iso8601_date")]
    pub start: DateTime<Utc>,
    #[serde(rename = "endExclusive", with = "iso8601_date")]
    pub end_exclusive: DateTime<Utc>,
    #[serde(rename = "timeZoneID")]
    pub time_zone_id: String,
}

impl CalendarRangeCoverage {
    /// Creates coverage metadata for a calendar date range.
    pub fn from_range(range: &CalendarDateRange) -> Self {
        Self {
            start: range.start,
            end_exclusive: range.end_exclusive,
            time_zone_id: range.time_zone.to_string(),
        }
    }

    /// Returns whether this coverage encloses `range` in the same timezone.
    pub fn covers(&self, range: &CalendarDateRange) -> bool {
        self.time_zone_id == range.time_zone.to_string()
            && self.start <= range.start
            && self.end_exclusive >= range.end_exclusive
    }
}

/// Events fetched for one calendar interval and the calendar set used by the query.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarRangeCacheEntry {
    pub coverage: CalendarRangeCoverage,
    #[serde(rename = "calendarIDs")]
    pub calendar_ids: Vec<String>,
    #[serde(with = "domain_json")]
    pub events: Vec<CalendarEvent>,
    #[serde(with = "iso8601_date")]
    pub fetched_at: DateTime<Utc>,
    #[serde(rename = "lastUsedAt", with = "iso8601_date")]
    pub last_used_at: DateTime<Utc>,
}

/// Persisted calendar and task data used to restore the workspace.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSnapshot {
    #[serde(with = "domain_json")]
    pub calendars: Vec<CalendarInfo>,
    #[serde(with = "domain_json")]
    pub events: Vec<CalendarEvent>,
    #[serde(with = "domain_json")]
    pub task_lists: Vec<TaskList>,
    #[serde(with = "domain_json")]
    pub tasks: Vec<GoogleTask>,
    #[serde(with = "iso8601_date")]
    pub fetched_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calendar_coverage: Option<CalendarRangeCoverage>,
    #[serde(
        rename = "calendarFetchedAt",
        default,
        skip_serializing_if = "Option::is_none",
        with = "optional_iso8601_date"
    )]
    pub calendar_fetched_at: Option<DateTime<Utc>>,
    #[serde(
        rename = "tasksFetchedAt",
        default,
        skip_serializing_if = "Option::is_none",
        with = "optional_iso8601_date"
    )]
    pub tasks_fetched_at: Option<DateTime<Utc>>,
    #[serde(
        rename = "calendarMetadataFetchedAt",
        default,
        skip_serializing_if = "Option::is_none",
        with = "optional_iso8601_date"
    )]
    pub calendar_metadata_fetched_at: Option<DateTime<Utc>>,
    #[serde(
        rename = "calendarRangeEntries",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub calendar_range_entries: Option<Vec<CalendarRangeCacheEntry>>,
}

impl WorkspaceSnapshot {
    /// Creates the same empty, distant-past snapshot as the Swift model.
    pub fn empty() -> Self {
        Self {
            calendars: Vec::new(),
            events: Vec::new(),
            task_lists: Vec::new(),
            tasks: Vec::new(),
            fetched_at: Utc
                .with_ymd_and_hms(1, 1, 1, 0, 0, 0)
                .single()
                .expect("year 1 is a valid UTC date"),
            calendar_coverage: None,
            calendar_fetched_at: None,
            tasks_fetched_at: None,
            calendar_metadata_fetched_at: None,
            calendar_range_entries: None,
        }
    }
}

mod iso8601_date {
    use super::*;

    pub fn serialize<S>(date: &DateTime<Utc>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&date.to_rfc3339_opts(SecondsFormat::Secs, true))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<DateTime<Utc>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        DateTime::parse_from_rfc3339(&value)
            .map(|date| date.with_timezone(&Utc))
            .map_err(serde::de::Error::custom)
    }
}

mod optional_iso8601_date {
    use super::*;

    pub fn serialize<S>(date: &Option<DateTime<Utc>>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match date {
            Some(date) => {
                serializer.serialize_some(&date.to_rfc3339_opts(SecondsFormat::Secs, true))
            }
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<DateTime<Utc>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Option::<String>::deserialize(deserializer)?
            .map(|value| {
                DateTime::parse_from_rfc3339(&value)
                    .map(|date| date.with_timezone(&Utc))
                    .map_err(serde::de::Error::custom)
            })
            .transpose()
    }
}

/// Adapts the existing domain models' chrono dates to Swift's ISO-8601 JSON
/// strategy and omits their synthesized-Codable `nil` values.
mod domain_json {
    use super::*;

    pub fn serialize<T, S>(value: &T, serializer: S) -> Result<S::Ok, S::Error>
    where
        T: Serialize,
        S: Serializer,
    {
        let mut value = serde_json::to_value(value).map_err(S::Error::custom)?;
        normalize_date_fields(&mut value).map_err(S::Error::custom)?;
        omit_null_fields(&mut value);
        value.serialize(serializer)
    }

    pub fn deserialize<'de, T, D>(deserializer: D) -> Result<T, D::Error>
    where
        T: DeserializeOwned,
        D: Deserializer<'de>,
    {
        T::deserialize(deserializer)
    }

    fn normalize_date_fields(value: &mut Value) -> Result<(), String> {
        match value {
            Value::Object(object) => {
                for (key, child) in object.iter_mut() {
                    if is_date_key(key) {
                        if let Value::String(raw) = child {
                            let parsed = DateTime::parse_from_rfc3339(raw)
                                .map_err(|error| format!("invalid {key} timestamp: {error}"))?;
                            *child =
                                Value::String(parsed.to_rfc3339_opts(SecondsFormat::Secs, true));
                        }
                    } else {
                        normalize_date_fields(child)?;
                    }
                }
                Ok(())
            }
            Value::Array(values) => values.iter_mut().try_for_each(normalize_date_fields),
            _ => Ok(()),
        }
    }

    fn is_date_key(key: &str) -> bool {
        matches!(key, "instant" | "updated")
    }

    fn omit_null_fields(value: &mut Value) {
        match value {
            Value::Object(object) => {
                object.retain(|_, child| !child.is_null());
                object.values_mut().for_each(omit_null_fields);
            }
            Value::Array(values) => values.iter_mut().for_each(omit_null_fields),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CalendarRangeCacheEntry, CalendarRangeCoverage, WorkspaceSnapshot};
    use crate::calendar_ranges::{CalendarDatePolicy, CalendarPresentationMode};
    use crate::domain::{CalendarEvent, CalendarInfo, EventTime, GoogleTask, TaskList};
    use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
    use chrono_tz::Tz;
    use serde_json::{Value, json};

    fn instant(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn range(day: &str, time_zone: Tz) -> crate::calendar_ranges::CalendarDateRange {
        let local =
            NaiveDateTime::parse_from_str(&format!("{day}T12:00:00"), "%Y-%m-%dT%H:%M:%S").unwrap();
        let at_noon = time_zone
            .from_local_datetime(&local)
            .single()
            .unwrap()
            .with_timezone(&Utc);
        CalendarDatePolicy::range_containing(at_noon, CalendarPresentationMode::Day, time_zone, 2)
            .unwrap()
    }

    fn sample_event(id: &str, calendar_id: &str) -> CalendarEvent {
        let start = instant("2026-03-19T13:07:45Z");
        let end = instant("2026-03-19T13:37:45Z");
        CalendarEvent {
            id: id.to_owned(),
            calendar_id: calendar_id.to_owned(),
            title: "Планирование".to_owned(),
            color_id: None,
            start: EventTime {
                raw_value: "2026-03-19T13:07:45Z".to_owned(),
                instant: Some(start.fixed_offset()),
                date_only: None,
                time_zone_id: Some("Europe/Moscow".to_owned()),
            },
            end: EventTime {
                raw_value: "2026-03-19T13:37:45Z".to_owned(),
                instant: Some(end.fixed_offset()),
                date_only: None,
                time_zone_id: Some("Europe/Moscow".to_owned()),
            },
            recurring: false,
            status: None,
            reminders: None,
            declined_by_current_user: None,
            location: None,
        }
    }

    fn sample_snapshot() -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            calendars: vec![CalendarInfo {
                id: "primary".to_owned(),
                title: "Основной".to_owned(),
                access_role: "owner".to_owned(),
                time_zone_id: Some("Europe/Moscow".to_owned()),
                color_hex: None,
                default_reminders: None,
            }],
            events: vec![
                sample_event("duplicate", "primary"),
                sample_event("duplicate", "work"),
            ],
            task_lists: vec![TaskList {
                id: "tasks".to_owned(),
                title: "Задачи".to_owned(),
                updated: Some(DateTime::parse_from_rfc3339("2026-03-19T13:07:45Z").unwrap()),
            }],
            tasks: vec![GoogleTask {
                id: "task-1".to_owned(),
                task_list_id: "tasks".to_owned(),
                title: "Подготовить заметки".to_owned(),
                notes: None,
                due: None,
                completed: false,
                deleted: false,
                updated: Some(DateTime::parse_from_rfc3339("2026-03-19T13:07:45Z").unwrap()),
                position: None,
                parent: None,
            }],
            fetched_at: instant("2026-03-19T13:07:45Z"),
            calendar_coverage: Some(CalendarRangeCoverage {
                start: instant("2026-03-19T00:00:00Z"),
                end_exclusive: instant("2026-03-20T00:00:00Z"),
                time_zone_id: "Europe/Moscow".to_owned(),
            }),
            calendar_fetched_at: Some(instant("2026-03-19T13:07:45Z")),
            tasks_fetched_at: None,
            calendar_metadata_fetched_at: None,
            calendar_range_entries: Some(vec![CalendarRangeCacheEntry {
                coverage: CalendarRangeCoverage {
                    start: instant("2026-03-19T00:00:00Z"),
                    end_exclusive: instant("2026-03-20T00:00:00Z"),
                    time_zone_id: "Europe/Moscow".to_owned(),
                },
                calendar_ids: vec!["primary".to_owned(), "work".to_owned()],
                events: vec![sample_event("duplicate", "primary")],
                fetched_at: instant("2026-03-19T13:07:45Z"),
                last_used_at: instant("2026-03-19T13:07:45Z"),
            }]),
        }
    }

    #[test]
    fn optional_google_event_color_survives_both_snapshot_and_range_cache() {
        let mut snapshot = sample_snapshot();
        let event = CalendarEvent::decode_api(
            &serde_json::json!({
                "id": "lavender", "colorId": "1",
                "start": {"dateTime": "2026-03-19T13:07:45Z"},
                "end": {"dateTime": "2026-03-19T13:37:45Z"}
            }),
            "primary",
        )
        .unwrap();
        assert_eq!(event.color_id.as_deref(), Some("1"));
        snapshot.events[0] = event.clone();
        snapshot.calendar_range_entries.as_mut().unwrap()[0].events[0] = event;
        let encoded = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(encoded["events"][0]["colorId"], "1");
        assert!(encoded["events"][1].get("colorId").is_none());
        assert_eq!(
            encoded["calendarRangeEntries"][0]["events"][0]["colorId"],
            "1"
        );
        let decoded: WorkspaceSnapshot = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, snapshot);
    }

    #[test]
    fn snapshot_round_trips_with_swift_iso8601_dates() {
        let snapshot = sample_snapshot();
        let encoded = serde_json::to_value(&snapshot).unwrap();
        let decoded: WorkspaceSnapshot = serde_json::from_value(encoded.clone()).unwrap();

        assert_eq!(decoded, snapshot);
        assert_eq!(encoded["fetchedAt"], "2026-03-19T13:07:45Z");
        assert_eq!(encoded["calendarFetchedAt"], "2026-03-19T13:07:45Z");
        assert_eq!(encoded["taskLists"][0]["updated"], "2026-03-19T13:07:45Z");
        assert_eq!(encoded["tasks"][0]["updated"], "2026-03-19T13:07:45Z");
        assert_eq!(
            encoded["events"][0]["start"]["instant"],
            "2026-03-19T13:07:45Z"
        );
        assert_eq!(
            encoded["calendarRangeEntries"][0]["fetchedAt"],
            "2026-03-19T13:07:45Z"
        );
        assert!(encoded["events"][0].get("status").is_none());
        assert!(encoded["calendars"][0].get("colorHex").is_none());
        assert!(encoded["calendars"][0].get("defaultReminders").is_none());
        assert!(encoded.get("tasksFetchedAt").is_none());
    }

    #[test]
    fn optional_snapshot_fields_may_be_absent_in_legacy_json() {
        let legacy = json!({
            "calendars": [],
            "events": [],
            "taskLists": [],
            "tasks": [],
            "fetchedAt": "2025-01-02T03:04:05Z"
        });
        let snapshot: WorkspaceSnapshot = serde_json::from_value(legacy).unwrap();

        assert!(snapshot.calendar_coverage.is_none());
        assert!(snapshot.calendar_fetched_at.is_none());
        assert!(snapshot.tasks_fetched_at.is_none());
        assert!(snapshot.calendar_metadata_fetched_at.is_none());
        assert!(snapshot.calendar_range_entries.is_none());
    }

    #[test]
    fn synthesized_codable_key_names_preserve_id_acronyms() {
        let snapshot = sample_snapshot();
        let value = serde_json::to_value(snapshot).unwrap();
        assert!(value.get("fetchedAt").is_some());
        assert!(value.get("taskLists").is_some());
        assert!(value.get("calendarCoverage").is_some());
        assert!(value.get("calendarRangeEntries").is_some());
        assert!(value.get("fetched_at").is_none());
        assert!(value.get("task_lists").is_none());
        assert!(value.get("calendar_coverage").is_none());
        assert!(value["calendars"][0].get("timeZoneID").is_some());
        assert!(value["events"][0].get("calendarID").is_some());
        assert!(value["tasks"][0].get("taskListID").is_some());
        assert!(
            value["calendarRangeEntries"][0]
                .get("calendarIDs")
                .is_some()
        );
        assert!(
            value["calendarRangeEntries"][0]["coverage"]
                .get("timeZoneID")
                .is_some()
        );
        assert!(
            value["calendarRangeEntries"][0]["coverage"]
                .get("endExclusive")
                .is_some()
        );
        assert!(value["calendarRangeEntries"][0].get("lastUsedAt").is_some());
        assert!(value["calendarRangeEntries"][0].get("fetched_at").is_none());
    }

    #[test]
    fn coverage_requires_matching_timezone_and_encloses_the_requested_interval() {
        let moscow: Tz = "Europe/Moscow".parse().unwrap();
        let la: Tz = "America/Los_Angeles".parse().unwrap();
        let requested = range("2026-03-19", moscow);
        let broad = crate::calendar_ranges::CalendarDateRange {
            start: requested.start - chrono::Duration::days(1),
            end_exclusive: requested.end_exclusive + chrono::Duration::days(1),
            time_zone: moscow,
        };
        let coverage = CalendarRangeCoverage::from_range(&broad);

        assert!(coverage.covers(&requested));
        assert!(!coverage.covers(&range("2026-03-19", la)));

        let too_narrow = CalendarRangeCoverage::from_range(&requested);
        let extended = crate::calendar_ranges::CalendarDateRange {
            start: requested.start - chrono::Duration::days(1),
            end_exclusive: requested.end_exclusive,
            time_zone: moscow,
        };
        assert!(!too_narrow.covers(&extended));
    }

    #[test]
    fn duplicate_event_ids_keep_their_calendar_composite_identity() {
        let snapshot = sample_snapshot();
        let first = &snapshot.events[0];
        let second = &snapshot.events[1];

        assert_eq!(first.id, second.id);
        assert_ne!(first.identity(), second.identity());
        assert_eq!(first.identity().calendar_id, "primary");
        assert_eq!(second.identity().calendar_id, "work");
    }

    #[test]
    fn empty_snapshot_uses_distant_past_and_omits_optional_wire_keys() {
        let snapshot = WorkspaceSnapshot::empty();
        let value = serde_json::to_value(snapshot).unwrap();

        assert_eq!(value["fetchedAt"], "0001-01-01T00:00:00Z");
        assert_eq!(value["calendars"], json!([]));
        assert!(value.get("calendarCoverage").is_none());
        assert!(value.get("calendarRangeEntries").is_none());
    }

    #[test]
    fn snapshot_fixture_accepts_offset_iso8601_timestamps() {
        let fixture: Value = json!({
            "calendars": [],
            "events": [],
            "taskLists": [],
            "tasks": [],
            "fetchedAt": "2026-03-19T16:07:45+03:00",
            "calendarFetchedAt": "2026-03-19T16:07:45+03:00"
        });
        let snapshot: WorkspaceSnapshot = serde_json::from_value(fixture).unwrap();

        assert_eq!(snapshot.fetched_at, instant("2026-03-19T13:07:45Z"));
        assert_eq!(
            snapshot.calendar_fetched_at,
            Some(instant("2026-03-19T13:07:45Z"))
        );
    }
}
