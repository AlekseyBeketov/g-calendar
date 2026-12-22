use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, TimeDelta};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::fmt;
use std::str::FromStr;

/// A Gregorian calendar date without a time or timezone.
///
/// The wire representation is deliberately the canonical `YYYY-MM-DD` string
/// used by Google Tasks. It is not an instant and must not be shifted by a
/// timezone conversion.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DateOnly(NaiveDate);

impl DateOnly {
    pub fn from_ymd(year: i32, month: u32, day: u32) -> Option<Self> {
        if !(1..=9999).contains(&year) {
            return None;
        }
        NaiveDate::from_ymd_opt(year, month, day).map(Self)
    }

    pub fn parse(value: &str) -> Result<Self, DateOnlyParseError> {
        if value.len() != 10
            || value.as_bytes().get(4) != Some(&b'-')
            || value.as_bytes().get(7) != Some(&b'-')
        {
            return Err(DateOnlyParseError);
        }

        let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| DateOnlyParseError)?;
        if !(1..=9999).contains(&date.year()) || date.format("%Y-%m-%d").to_string() != value {
            return Err(DateOnlyParseError);
        }
        Ok(Self(date))
    }

    pub fn year(self) -> i32 {
        self.0.year()
    }

    pub fn month(self) -> u32 {
        self.0.month()
    }

    pub fn day(self) -> u32 {
        self.0.day()
    }

    pub fn checked_add_days(self, days: i64) -> Option<Self> {
        let delta = TimeDelta::try_days(days)?;
        let shifted = self.0.checked_add_signed(delta)?;
        (1..=9999)
            .contains(&shifted.year())
            .then_some(Self(shifted))
    }

    pub fn as_naive_date(self) -> NaiveDate {
        self.0
    }
}

impl fmt::Display for DateOnly {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{:04}-{:02}-{:02}",
            self.year(),
            self.month(),
            self.day()
        )
    }
}

impl FromStr for DateOnly {
    type Err = DateOnlyParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl Serialize for DateOnly {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for DateOnly {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct DateOnlyVisitor;

        impl Visitor<'_> for DateOnlyVisitor {
            type Value = DateOnly;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a canonical YYYY-MM-DD date")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                DateOnly::parse(value).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(DateOnlyVisitor)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DateOnlyParseError;

impl fmt::Display for DateOnlyParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invalid date-only value")
    }
}

impl std::error::Error for DateOnlyParseError {}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct CalendarEventIdentity {
    #[serde(rename = "calendarID")]
    pub calendar_id: String,
    #[serde(rename = "eventID")]
    pub event_id: String,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct TaskSelectionIdentity {
    #[serde(rename = "taskListID")]
    pub task_list_id: String,
    #[serde(rename = "taskID")]
    pub task_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GooglePopupReminder {
    pub method: String,
    pub minutes: i64,
}

impl GooglePopupReminder {
    pub fn decode_list(value: Option<&Value>) -> Result<Option<Vec<Self>>, ModelError> {
        let Some(value) = value else {
            return Ok(None);
        };
        let Some(entries) = value.as_array() else {
            return Err(ModelError::InvalidResponse("reminders_shape"));
        };

        entries
            .iter()
            .map(|entry| {
                let Some(object) = entry.as_object() else {
                    return Err(ModelError::InvalidResponse("reminder_shape"));
                };
                let method = object
                    .get("method")
                    .and_then(Value::as_str)
                    .ok_or(ModelError::InvalidResponse("reminder_shape"))?;
                let minutes = object
                    .get("minutes")
                    .and_then(Value::as_i64)
                    .filter(|minutes| (0..=40_320).contains(minutes))
                    .ok_or(ModelError::InvalidResponse("reminder_shape"))?;
                Ok(Self {
                    method: method.to_owned(),
                    minutes,
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GoogleEventReminders {
    #[serde(rename = "useDefault")]
    pub use_default: bool,
    pub overrides: Vec<GooglePopupReminder>,
}

impl GoogleEventReminders {
    fn decode(value: Option<&Value>) -> Result<Option<Self>, ModelError> {
        let Some(value) = value else {
            return Ok(None);
        };
        let Some(object) = value.as_object() else {
            return Err(ModelError::InvalidResponse("event_reminders_shape"));
        };
        let use_default = object
            .get("useDefault")
            .and_then(Value::as_bool)
            .ok_or(ModelError::InvalidResponse("event_reminders_shape"))?;
        let overrides =
            GooglePopupReminder::decode_list(object.get("overrides"))?.unwrap_or_default();
        Ok(Some(Self {
            use_default,
            overrides,
        }))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CalendarInfo {
    pub id: String,
    pub title: String,
    #[serde(rename = "accessRole")]
    pub access_role: String,
    #[serde(rename = "timeZoneID")]
    pub time_zone_id: Option<String>,
    #[serde(rename = "colorHex")]
    pub color_hex: Option<String>,
    #[serde(rename = "defaultReminders")]
    pub default_reminders: Option<Vec<GooglePopupReminder>>,
}

/// A typed view of Google's calendar access role.
///
/// The wire model keeps the original role string so snapshots remain
/// compatible and future Google roles are not discarded. Unknown role values
/// stay read-only until the application explicitly understands them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CalendarAccessRole {
    Owner,
    Writer,
    Reader,
    FreeBusyReader,
    Unknown(String),
}

impl CalendarAccessRole {
    pub fn from_api(value: &str) -> Self {
        match value {
            "owner" => Self::Owner,
            "writer" => Self::Writer,
            "reader" => Self::Reader,
            "freeBusyReader" => Self::FreeBusyReader,
            other => Self::Unknown(other.to_owned()),
        }
    }

    pub fn can_write(&self) -> bool {
        matches!(self, Self::Owner | Self::Writer)
    }
}

impl CalendarInfo {
    pub fn typed_access_role(&self) -> CalendarAccessRole {
        CalendarAccessRole::from_api(&self.access_role)
    }

    pub fn is_writable(&self) -> bool {
        self.typed_access_role().can_write()
    }

    pub fn decode_api(value: &Value) -> Result<Self, ModelError> {
        let Some(object) = value.as_object() else {
            return Err(ModelError::InvalidResponse("calendar_shape"));
        };
        let id = string_field(object, "id").ok_or(ModelError::InvalidResponse("calendar_shape"))?;
        let title = optional_string_field(object, "summaryOverride")
            .or_else(|| optional_string_field(object, "summary"))
            .ok_or(ModelError::InvalidResponse("calendar_shape"))?;
        let access_role = string_field(object, "accessRole")
            .ok_or(ModelError::InvalidResponse("calendar_shape"))?;
        let default_reminders = Some(
            GooglePopupReminder::decode_list(object.get("defaultReminders"))?.unwrap_or_default(),
        );

        Ok(Self {
            id: id.to_owned(),
            title: title.to_owned(),
            access_role: access_role.to_owned(),
            time_zone_id: optional_string_field(object, "timeZone").map(str::to_owned),
            color_hex: optional_string_field(object, "backgroundColor").map(str::to_owned),
            default_reminders,
        })
    }

    pub fn from_api_json(json: &str) -> Result<Self, ModelError> {
        let value: Value = serde_json::from_str(json)?;
        Self::decode_api(&value)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EventTime {
    #[serde(rename = "rawValue")]
    pub raw_value: String,
    pub instant: Option<DateTime<FixedOffset>>,
    #[serde(rename = "dateOnly")]
    pub date_only: Option<DateOnly>,
    #[serde(rename = "timeZoneID")]
    pub time_zone_id: Option<String>,
}

impl EventTime {
    pub fn is_all_day(&self) -> bool {
        self.date_only.is_some()
    }

    fn decode_api(value: &Value) -> Result<Self, ModelError> {
        let Some(object) = value.as_object() else {
            return Err(ModelError::InvalidResponse("event_time"));
        };
        let time_zone_id = optional_string_field(object, "timeZone").map(str::to_owned);

        if let Some(raw) = optional_string_field(object, "date")
            && let Ok(date) = DateOnly::parse(raw)
        {
            return Ok(Self {
                raw_value: raw.to_owned(),
                instant: None,
                date_only: Some(date),
                time_zone_id,
            });
        }
        if let Some(raw) = optional_string_field(object, "dateTime")
            && let Ok(instant) = DateTime::parse_from_rfc3339(raw)
        {
            return Ok(Self {
                raw_value: raw.to_owned(),
                instant: Some(instant),
                date_only: None,
                time_zone_id,
            });
        }
        Err(ModelError::InvalidResponse("event_time"))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CalendarEvent {
    pub id: String,
    #[serde(rename = "calendarID")]
    pub calendar_id: String,
    pub title: String,
    #[serde(rename = "colorId", default, skip_serializing_if = "Option::is_none")]
    pub color_id: Option<String>,
    pub start: EventTime,
    pub end: EventTime,
    pub recurring: bool,
    pub status: Option<String>,
    pub reminders: Option<GoogleEventReminders>,
    #[serde(rename = "declinedByCurrentUser")]
    pub declined_by_current_user: Option<bool>,
    pub location: Option<String>,
}

impl CalendarEvent {
    pub fn decode_api(value: &Value, calendar_id: &str) -> Result<Self, ModelError> {
        let Some(object) = value.as_object() else {
            return Err(ModelError::InvalidResponse("event_shape"));
        };
        let id = string_field(object, "id")
            .filter(|id| !id.trim().is_empty())
            .ok_or(ModelError::InvalidResponse("event_shape"))?;
        let start = object
            .get("start")
            .ok_or(ModelError::InvalidResponse("event_shape"))?;
        let end = object
            .get("end")
            .ok_or(ModelError::InvalidResponse("event_shape"))?;
        let title = optional_string_field(object, "summary")
            .filter(|title| !title.is_empty())
            .unwrap_or("Без названия")
            .to_owned();
        let recurring = object.contains_key("recurringEventId")
            || object
                .get("recurrence")
                .and_then(Value::as_array)
                .is_some_and(|recurrence| {
                    !recurrence.is_empty() && recurrence.iter().all(Value::is_string)
                });
        let status = optional_string_field(object, "status").map(str::to_owned);
        let reminders = GoogleEventReminders::decode(object.get("reminders"))?;
        let declined_by_current_user = object
            .get("attendees")
            .and_then(Value::as_array)
            .filter(|attendees| attendees.iter().all(Value::is_object))
            .map(|attendees| {
                attendees.iter().any(|attendee| {
                    attendee.get("self").and_then(Value::as_bool) == Some(true)
                        && attendee.get("responseStatus").and_then(Value::as_str)
                            == Some("declined")
                })
            });
        let location = optional_string_field(object, "location")
            .map(str::trim)
            .filter(|location| !location.is_empty())
            .map(str::to_owned);

        Ok(Self {
            id: id.to_owned(),
            calendar_id: calendar_id.to_owned(),
            title,
            color_id: optional_string_field(object, "colorId").map(str::to_owned),
            start: EventTime::decode_api(start)?,
            end: EventTime::decode_api(end)?,
            recurring,
            status,
            reminders,
            declined_by_current_user,
            location,
        })
    }

    pub fn from_api_json(json: &str, calendar_id: &str) -> Result<Self, ModelError> {
        let value: Value = serde_json::from_str(json)?;
        Self::decode_api(&value, calendar_id)
    }

    pub fn is_all_day(&self) -> bool {
        self.start.is_all_day() && self.end.is_all_day()
    }

    /// Google Calendar all-day end dates are exclusive.
    pub fn visible_all_day_end(&self) -> Option<DateOnly> {
        if !self.is_all_day() {
            return None;
        }
        self.end.date_only?.checked_add_days(-1)
    }

    pub fn identity(&self) -> CalendarEventIdentity {
        CalendarEventIdentity {
            calendar_id: self.calendar_id.clone(),
            event_id: self.id.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TaskList {
    pub id: String,
    pub title: String,
    pub updated: Option<DateTime<FixedOffset>>,
}

impl TaskList {
    pub fn decode_api(value: &Value) -> Result<Self, ModelError> {
        let Some(object) = value.as_object() else {
            return Err(ModelError::InvalidResponse("task_list_shape"));
        };
        let id =
            string_field(object, "id").ok_or(ModelError::InvalidResponse("task_list_shape"))?;
        let title =
            string_field(object, "title").ok_or(ModelError::InvalidResponse("task_list_shape"))?;
        let updated = optional_string_field(object, "updated").and_then(parse_instant);
        Ok(Self {
            id: id.to_owned(),
            title: title.to_owned(),
            updated,
        })
    }

    pub fn from_api_json(json: &str) -> Result<Self, ModelError> {
        let value: Value = serde_json::from_str(json)?;
        Self::decode_api(&value)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GoogleTask {
    pub id: String,
    #[serde(rename = "taskListID")]
    pub task_list_id: String,
    pub title: String,
    pub notes: Option<String>,
    pub due: Option<DateOnly>,
    pub completed: bool,
    pub deleted: bool,
    pub updated: Option<DateTime<FixedOffset>>,
    pub position: Option<String>,
    pub parent: Option<String>,
}

impl GoogleTask {
    pub fn decode_api(value: &Value, task_list_id: &str) -> Result<Self, ModelError> {
        let Some(object) = value.as_object() else {
            return Err(ModelError::InvalidResponse("task_shape"));
        };
        let id = string_field(object, "id").ok_or(ModelError::InvalidResponse("task_shape"))?;
        let title =
            string_field(object, "title").ok_or(ModelError::InvalidResponse("task_shape"))?;
        let due = match optional_string_field(object, "due") {
            Some(raw) => {
                let date_prefix: String = raw.chars().take(10).collect();
                Some(
                    DateOnly::parse(&date_prefix)
                        .map_err(|_| ModelError::InvalidResponse("task_due_date"))?,
                )
            }
            None => None,
        };
        let completed = optional_string_field(object, "status") == Some("completed");
        let deleted = object
            .get("deleted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let updated = optional_string_field(object, "updated").and_then(parse_instant);
        Ok(Self {
            id: id.to_owned(),
            task_list_id: task_list_id.to_owned(),
            title: title.to_owned(),
            notes: optional_string_field(object, "notes").map(str::to_owned),
            due,
            completed,
            deleted,
            updated,
            position: optional_string_field(object, "position").map(str::to_owned),
            parent: optional_string_field(object, "parent").map(str::to_owned),
        })
    }

    pub fn from_api_json(json: &str, task_list_id: &str) -> Result<Self, ModelError> {
        let value: Value = serde_json::from_str(json)?;
        Self::decode_api(&value, task_list_id)
    }

    pub fn selection_identity(&self) -> TaskSelectionIdentity {
        TaskSelectionIdentity {
            task_list_id: self.task_list_id.clone(),
            task_id: self.id.clone(),
        }
    }
}

#[derive(Debug)]
pub enum ModelError {
    Json(serde_json::Error),
    InvalidResponse(&'static str),
}

impl fmt::Display for ModelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => write!(formatter, "invalid JSON: {error}"),
            Self::InvalidResponse(code) => write!(formatter, "invalid response: {code}"),
        }
    }
}

impl std::error::Error for ModelError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            Self::InvalidResponse(_) => None,
        }
    }
}

impl From<serde_json::Error> for ModelError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

fn string_field<'a>(object: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

fn optional_string_field<'a>(
    object: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Option<&'a str> {
    string_field(object, key)
}

fn parse_instant(value: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(value).ok()
}

#[cfg(test)]
mod tests {
    use super::{
        CalendarAccessRole, CalendarEvent, CalendarInfo, DateOnly, GoogleTask, TaskList,
        TaskSelectionIdentity,
    };
    use serde_json::Value;

    fn fixture(name: &str) -> &'static str {
        match name {
            "events-page-1.json" => include_str!("../Tests/Fixtures/events-page-1.json"),
            "tasks-page-1.json" => include_str!("../Tests/Fixtures/tasks-page-1.json"),
            "calendars-page-1.json" => include_str!("../Tests/Fixtures/calendars-page-1.json"),
            "tasklists-page-1.json" => include_str!("../Tests/Fixtures/tasklists-page-1.json"),
            _ => panic!("unknown fixture {name}"),
        }
    }

    #[test]
    fn date_only_is_strict_ordered_and_serializes_as_a_string() {
        let leap_day: DateOnly = "2024-02-29".parse().unwrap();
        let following_day = leap_day.checked_add_days(1).unwrap();
        assert_eq!(following_day.to_string(), "2024-03-01");
        assert!(leap_day < following_day);
        assert_eq!(
            leap_day.checked_add_days(-1).unwrap().to_string(),
            "2024-02-28"
        );
        assert_eq!(serde_json::to_string(&leap_day).unwrap(), "\"2024-02-29\"");
        assert_eq!(
            serde_json::from_str::<DateOnly>("\"2024-02-29\"").unwrap(),
            leap_day
        );

        for invalid in [
            "2023-02-29",
            "2026-13-01",
            "2026-04-31",
            "2026-2-03",
            "2026/02/03",
            "2026-02-03 ",
        ] {
            assert!(
                invalid.parse::<DateOnly>().is_err(),
                "accepted invalid date {invalid}"
            );
        }
        assert!(serde_json::from_str::<DateOnly>("2026-02-03").is_err());
        assert!(DateOnly::from_ymd(10_000, 1, 1).is_none());
        assert!(DateOnly::from_ymd(2026, 2, 29).is_none());
    }

    #[test]
    fn calendar_mapping_uses_google_fields_and_writability_roles() {
        let page: Value = serde_json::from_str(fixture("calendars-page-1.json")).unwrap();
        let first = &page["items"][0];
        let calendar = CalendarInfo::decode_api(first).unwrap();
        assert_eq!(calendar.id, "calendar-fixture-1");
        assert_eq!(calendar.title, "Synthetic Calendar One");
        assert_eq!(
            calendar.time_zone_id.as_deref(),
            Some("America/Los_Angeles")
        );
        assert!(calendar.is_writable());
        assert_eq!(calendar.default_reminders, Some(vec![]));
        assert!(
            !CalendarInfo::from_api_json(
                r#"{"id":"reader","summary":"Synthetic","accessRole":"reader"}"#
            )
            .unwrap()
            .is_writable()
        );
        let owner = CalendarInfo::from_api_json(
            r#"{"id":"owner","summaryOverride":"Synthetic override","summary":"Ignored","accessRole":"owner","futureField":true}"#
        )
        .unwrap();
        assert!(owner.is_writable());
        assert_eq!(owner.default_reminders, Some(vec![]));
    }

    #[test]
    fn typed_calendar_roles_preserve_unknown_values_and_default_them_to_read_only() {
        assert_eq!(
            CalendarAccessRole::from_api("owner"),
            CalendarAccessRole::Owner
        );
        assert_eq!(
            CalendarAccessRole::from_api("writer"),
            CalendarAccessRole::Writer
        );
        assert_eq!(
            CalendarAccessRole::from_api("reader"),
            CalendarAccessRole::Reader
        );
        assert_eq!(
            CalendarAccessRole::from_api("freeBusyReader"),
            CalendarAccessRole::FreeBusyReader
        );

        for role in ["reader", "freeBusyReader", "futureRole"] {
            let calendar = CalendarInfo::from_api_json(&format!(
                r#"{{"id":"calendar","summary":"Synthetic","accessRole":"{role}"}}"#
            ))
            .unwrap();
            assert!(!calendar.is_writable(), "role {role} must stay read-only");
            assert_eq!(
                serde_json::to_value(&calendar).unwrap()["accessRole"],
                role,
                "the original Google role must remain in the serialized model"
            );
            if role == "futureRole" {
                assert_eq!(
                    calendar.typed_access_role(),
                    CalendarAccessRole::Unknown("futureRole".to_owned())
                );
            }
        }

        for role in ["owner", "writer"] {
            let calendar = CalendarInfo::from_api_json(&format!(
                r#"{{"id":"calendar","summary":"Synthetic","accessRole":"{role}"}}"#
            ))
            .unwrap();
            assert!(calendar.is_writable(), "role {role} must remain writable");
        }
    }

    #[test]
    fn task_mapping_discards_due_time_and_keeps_composite_identity() {
        let page: Value = serde_json::from_str(fixture("tasks-page-1.json")).unwrap();
        let task = GoogleTask::decode_api(&page["items"][0], "list-fixture-1").unwrap();
        assert_eq!(task.id, "task-fixture-1");
        assert_eq!(task.task_list_id, "list-fixture-1");
        assert_eq!(task.title, "Synthetic Task");
        assert_eq!(task.due.unwrap().to_string(), "2026-03-08");
        assert_eq!(
            task.selection_identity(),
            TaskSelectionIdentity {
                task_list_id: "list-fixture-1".to_owned(),
                task_id: "task-fixture-1".to_owned(),
            }
        );

        let task = GoogleTask::from_api_json(
            r#"{"id":"t","title":"Synthetic","due":"2026-03-08T23:45:00.000-07:00","status":"completed","deleted":false,"newApiField":{"ignored":true}}"#,
            "list",
        )
        .unwrap();
        assert_eq!(task.due.unwrap().to_string(), "2026-03-08");
        assert!(task.completed);
        assert!(
            GoogleTask::from_api_json(
                r#"{"id":"t","title":"Synthetic","due":"bad-value"}"#,
                "list"
            )
            .is_err()
        );
        assert!(GoogleTask::from_api_json(r#"{"title":"missing id"}"#, "list").is_err());
    }

    #[test]
    fn task_list_mapping_keeps_updated_as_an_instant() {
        let page: Value = serde_json::from_str(fixture("tasklists-page-1.json")).unwrap();
        let list = TaskList::decode_api(&page["items"][0]).unwrap();
        assert_eq!(list.id, "list-fixture-1");
        assert_eq!(list.title, "Synthetic List One");
        assert!(list.updated.is_none());
        assert!(
            TaskList::from_api_json(r#"{"id":"list","title":"Tasks","updated":"not-a-time"}"#)
                .unwrap()
                .updated
                .is_none()
        );
        assert!(TaskList::from_api_json(r#"{"id":"list"}"#).is_err());
    }

    #[test]
    fn all_day_event_maps_exclusive_end_and_ignores_unknown_fields() {
        let page: Value = serde_json::from_str(fixture("events-page-1.json")).unwrap();
        let event = CalendarEvent::decode_api(&page["items"][0], "calendar-fixture-1").unwrap();
        assert!(event.is_all_day());
        assert_eq!(
            event.visible_all_day_end().unwrap().to_string(),
            "2026-03-08"
        );
        assert_eq!(event.identity().calendar_id, "calendar-fixture-1");
        assert_eq!(event.title, "Synthetic all-day event");

        let invalid = CalendarEvent::from_api_json(
            r#"{"id":"broken","summary":"Missing end","start":{"date":"2026-03-08"},"newField":1}"#,
            "calendar",
        );
        assert!(invalid.is_err());
    }

    #[test]
    fn timed_event_retains_offset_recurrence_reminders_and_declined_status() {
        let event = CalendarEvent::from_api_json(
            r#"{"id":"recur-1","summary":"","start":{"dateTime":"2026-11-01T01:30:00-07:00","timeZone":"America/Los_Angeles"},"end":{"dateTime":"2026-11-01T02:30:00-08:00","timeZone":"America/Los_Angeles"},"recurringEventId":"series-1","attendees":[{"self":true,"responseStatus":"declined"}],"location":"  Room  ","reminders":{"useDefault":false,"overrides":[{"method":"popup","minutes":10}]}}"#,
            "calendar",
        )
        .unwrap();
        assert_eq!(event.title, "Без названия");
        assert!(event.recurring);
        assert!(!event.is_all_day());
        assert_eq!(event.start.raw_value, "2026-11-01T01:30:00-07:00");
        assert_eq!(
            event.start.time_zone_id.as_deref(),
            Some("America/Los_Angeles")
        );
        assert_eq!(
            event.start.instant.unwrap().offset().local_minus_utc(),
            -7 * 60 * 60
        );
        assert_eq!(event.declined_by_current_user, Some(true));
        assert_eq!(event.location.as_deref(), Some("Room"));
        let reminders = event.reminders.unwrap();
        assert!(!reminders.use_default);
        assert_eq!(reminders.overrides[0].minutes, 10);

        for bad_reminders in [
            r#"{"useDefault":"false"}"#,
            r#"{"useDefault":false,"overrides":null}"#,
            r#"{"useDefault":false,"overrides":[{"method":"popup","minutes":10.5}]}"#,
            r#"{"useDefault":false,"overrides":[{"method":"popup","minutes":40321}]}"#,
        ] {
            let json = format!(
                r#"{{"id":"event","start":{{"date":"2026-03-08"}},"end":{{"date":"2026-03-09"}},"reminders":{bad_reminders}}}"#
            );
            assert!(CalendarEvent::from_api_json(&json, "calendar").is_err());
        }
    }
}
