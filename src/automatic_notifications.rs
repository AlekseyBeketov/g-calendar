//! Deterministic planning for Google Calendar popup reminder notifications.
//!
//! This module is deliberately side-effect free. It only plans notifications
//! from complete calendar reads and identifies stale requests that can safely
//! be removed. The native UserNotifications adapter and Google reader live at
//! their own platform boundaries.

use crate::domain::{CalendarEvent, CalendarEventIdentity, CalendarInfo};
use crate::macos_notifications::{AUTOMATIC_NOTIFICATION_PREFIX, NotificationRequest};
use chrono::{DateTime, Duration, Utc};
use ring::digest::{SHA256, digest};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::str::FromStr;

pub const AUTOMATIC_NOTIFICATION_HORIZON: Duration = Duration::days(30);
pub const AUTOMATIC_NOTIFICATION_MAXIMUM_OFFSET_MINUTES: i64 = 40_320;

#[derive(Clone, Eq, PartialEq)]
pub struct AutomaticNotificationRequest {
    pub identifier: String,
    pub namespace: String,
    pub calendar_id: String,
    pub resource_id: String,
    pub offset_minutes: i64,
    pub title: String,
    pub subtitle: Option<String>,
    pub body: String,
    pub fire_date: DateTime<Utc>,
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct AutomaticNotificationPlan {
    pub requests: Vec<AutomaticNotificationRequest>,
    /// Events whose reminder settings were not fully known. Existing requests
    /// for these events are protected from pruning until a complete read.
    pub protected_event_ids: HashSet<CalendarEventIdentity>,
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct AutomaticNotificationRead {
    pub calendars: Vec<CalendarInfo>,
    /// An entry is present only after all pages for that calendar succeeded.
    pub events_by_calendar: BTreeMap<String, Vec<CalendarEvent>>,
    pub failed_calendar_ids: BTreeSet<String>,
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct AutomaticNotificationReconciliation {
    pub desired: Vec<AutomaticNotificationRequest>,
    pub upsert_requests: Vec<AutomaticNotificationRequest>,
    pub remove_identifiers: Vec<String>,
    pub failed_calendar_count: usize,
    pub protected_event_count: usize,
}

/// Build requests for one calendar using the same stable identifiers and
/// scheduling window as the Swift implementation.
pub fn plan_calendar(
    calendar: &CalendarInfo,
    events: &[CalendarEvent],
    namespace: &str,
    now: DateTime<Utc>,
    local_timezone: chrono_tz::Tz,
) -> AutomaticNotificationPlan {
    let mut result = AutomaticNotificationPlan::default();
    if namespace.is_empty() || namespace.contains('\0') {
        return result;
    }
    let horizon_end = now + AUTOMATIC_NOTIFICATION_HORIZON;

    for event in events
        .iter()
        .filter(|event| event.calendar_id == calendar.id)
    {
        if event.is_all_day()
            || event.status.as_deref() == Some("cancelled")
            || event.declined_by_current_user == Some(true)
        {
            continue;
        }
        let Some(start) = event.start.instant.as_ref() else {
            continue;
        };
        let identity = event.identity();
        let Some(reminders) = event.reminders.as_ref() else {
            result.protected_event_ids.insert(identity);
            continue;
        };
        let offsets = if reminders.use_default {
            let Some(defaults) = calendar.default_reminders.as_ref() else {
                result.protected_event_ids.insert(identity);
                continue;
            };
            defaults.as_slice()
        } else {
            reminders.overrides.as_slice()
        };

        let mut offsets: Vec<_> = offsets
            .iter()
            .filter(|reminder| {
                reminder.method == "popup"
                    && (0..=AUTOMATIC_NOTIFICATION_MAXIMUM_OFFSET_MINUTES)
                        .contains(&reminder.minutes)
            })
            .map(|reminder| reminder.minutes)
            .collect();
        offsets.sort_unstable();
        offsets.dedup();

        for offset in offsets {
            let Some(fire_date) = start
                .with_timezone(&Utc)
                .checked_sub_signed(Duration::minutes(offset))
            else {
                continue;
            };
            if fire_date <= now || fire_date > horizon_end {
                continue;
            }
            result.requests.push(AutomaticNotificationRequest {
                identifier: automatic_notification_identifier(namespace, &identity, offset),
                namespace: namespace.to_owned(),
                calendar_id: event.calendar_id.clone(),
                resource_id: event.id.clone(),
                offset_minutes: offset,
                title: event.title.clone(),
                subtitle: event_subtitle(event, calendar, local_timezone),
                body: event.location.clone().unwrap_or_default(),
                fire_date,
            });
        }
    }

    result.requests.sort_by(|left, right| {
        left.fire_date
            .cmp(&right.fire_date)
            .then_with(|| left.identifier.cmp(&right.identifier))
    });
    result
}

/// Combine only complete per-calendar reads. Incomplete calendars are kept
/// out of the desired set and do not authorize pruning their existing requests.
pub fn plan_read(
    read: &AutomaticNotificationRead,
    namespace: &str,
    now: DateTime<Utc>,
    local_timezone: chrono_tz::Tz,
) -> AutomaticNotificationPlan {
    let mut combined = AutomaticNotificationPlan::default();
    for calendar in &read.calendars {
        if read.failed_calendar_ids.contains(&calendar.id) {
            continue;
        }
        let Some(events) = read.events_by_calendar.get(&calendar.id) else {
            continue;
        };
        let plan = plan_calendar(calendar, events, namespace, now, local_timezone);
        combined.requests.extend(plan.requests);
        combined
            .protected_event_ids
            .extend(plan.protected_event_ids);
    }
    combined.requests.sort_by(|left, right| {
        left.fire_date
            .cmp(&right.fire_date)
            .then_with(|| left.identifier.cmp(&right.identifier))
    });
    combined
}

/// Determine which prior pending notifications can be removed after a read.
/// A failed calendar or event with unknown reminder settings protects its
/// existing requests. Events beyond the rolling horizon are left for a later
/// refresh, matching the source application's reconciliation policy.
pub fn reconcile_pending(
    read: &AutomaticNotificationRead,
    plan: &AutomaticNotificationPlan,
    pending: &[AutomaticNotificationRequest],
    namespace: &str,
    now: DateTime<Utc>,
) -> AutomaticNotificationReconciliation {
    let desired_by_id: BTreeMap<_, _> = plan
        .requests
        .iter()
        .map(|request| (request.identifier.as_str(), request))
        .collect();
    let previous_by_id: BTreeMap<_, _> = pending
        .iter()
        .filter(|request| request.namespace == namespace)
        .map(|request| (request.identifier.as_str(), request))
        .collect();
    let mut upsert_requests: Vec<_> = plan
        .requests
        .iter()
        .filter(|request| {
            previous_by_id
                .get(request.identifier.as_str())
                .is_none_or(|previous| *previous != *request)
        })
        .cloned()
        .collect();
    upsert_requests.sort_by(|left, right| {
        left.fire_date
            .cmp(&right.fire_date)
            .then_with(|| left.identifier.cmp(&right.identifier))
    });
    let known_calendar_ids: HashSet<_> = read
        .calendars
        .iter()
        .map(|calendar| calendar.id.as_str())
        .collect();
    let horizon_end = now + AUTOMATIC_NOTIFICATION_HORIZON;
    let mut remove_identifiers: Vec<_> = pending
        .iter()
        .filter(|request| {
            if request.namespace != namespace
                || desired_by_id.contains_key(request.identifier.as_str())
            {
                return false;
            }
            if !known_calendar_ids.contains(request.calendar_id.as_str()) {
                return true;
            }
            if read.failed_calendar_ids.contains(&request.calendar_id)
                || !read.events_by_calendar.contains_key(&request.calendar_id)
                || plan.protected_event_ids.contains(&CalendarEventIdentity {
                    calendar_id: request.calendar_id.clone(),
                    event_id: request.resource_id.clone(),
                })
            {
                return false;
            }
            request.fire_date <= horizon_end
        })
        .map(|request| request.identifier.clone())
        .collect();
    remove_identifiers.sort();
    remove_identifiers.dedup();

    AutomaticNotificationReconciliation {
        desired: plan.requests.clone(),
        upsert_requests,
        remove_identifiers,
        failed_calendar_count: read.failed_calendar_ids.len(),
        protected_event_count: plan.protected_event_ids.len(),
    }
}

/// Returns the exact identifier algorithm used by Swift:
/// `prefix + SHA256(namespace + NUL + stableEventKey + NUL + offset).hex`.
pub fn automatic_notification_identifier(
    namespace: &str,
    identity: &CalendarEventIdentity,
    offset_minutes: i64,
) -> String {
    let key = format!(
        "{namespace}\0{}\0{offset_minutes}",
        event_stable_key(identity)
    );
    let hash = digest(&SHA256, key.as_bytes());
    let mut identifier =
        String::with_capacity(AUTOMATIC_NOTIFICATION_PREFIX.len() + hash.as_ref().len() * 2);
    identifier.push_str(AUTOMATIC_NOTIFICATION_PREFIX);
    for byte in hash.as_ref() {
        use std::fmt::Write as _;
        let _ = write!(identifier, "{byte:02x}");
    }
    identifier
}

pub fn to_notification_request(request: &AutomaticNotificationRequest) -> NotificationRequest {
    NotificationRequest {
        identifier: request.identifier.clone(),
        title: request.title.clone(),
        subtitle: request.subtitle.clone(),
        body: request.body.clone(),
        fire_date: request.fire_date,
        metadata: BTreeMap::from([
            ("workspaceContext".to_owned(), request.namespace.clone()),
            ("calendarID".to_owned(), request.calendar_id.clone()),
            ("resourceID".to_owned(), request.resource_id.clone()),
            (
                "offsetMinutes".to_owned(),
                request.offset_minutes.to_string(),
            ),
        ]),
    }
}

/// Decodes an OS pending payload only if its profile/event metadata and
/// content-derived stable identifier agree.
pub fn from_notification_request(
    request: &NotificationRequest,
) -> Option<AutomaticNotificationRequest> {
    if !request
        .identifier
        .starts_with(AUTOMATIC_NOTIFICATION_PREFIX)
    {
        return None;
    }
    let namespace = request.metadata.get("workspaceContext")?;
    let calendar_id = request.metadata.get("calendarID")?;
    let resource_id = request.metadata.get("resourceID")?;
    let offset_minutes = request.metadata.get("offsetMinutes")?.parse().ok()?;
    if namespace.is_empty()
        || namespace.contains('\0')
        || calendar_id.is_empty()
        || resource_id.is_empty()
        || !(0..=AUTOMATIC_NOTIFICATION_MAXIMUM_OFFSET_MINUTES).contains(&offset_minutes)
    {
        return None;
    }
    let identity = CalendarEventIdentity {
        calendar_id: calendar_id.clone(),
        event_id: resource_id.clone(),
    };
    if automatic_notification_identifier(namespace, &identity, offset_minutes) != request.identifier
    {
        return None;
    }
    Some(AutomaticNotificationRequest {
        identifier: request.identifier.clone(),
        namespace: namespace.clone(),
        calendar_id: calendar_id.clone(),
        resource_id: resource_id.clone(),
        offset_minutes,
        title: request.title.clone(),
        subtitle: request.subtitle.clone(),
        body: request.body.clone(),
        fire_date: request.fire_date,
    })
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

fn event_subtitle(
    event: &CalendarEvent,
    calendar: &CalendarInfo,
    local_timezone: chrono_tz::Tz,
) -> Option<String> {
    let start = event.start.instant.as_ref()?;
    let end = event.end.instant.as_ref()?;
    let timezone = event
        .start
        .time_zone_id
        .as_deref()
        .and_then(|value| chrono_tz::Tz::from_str(value).ok())
        .or_else(|| {
            calendar
                .time_zone_id
                .as_deref()
                .and_then(|value| chrono_tz::Tz::from_str(value).ok())
        })
        .unwrap_or(local_timezone);
    let start = start.with_timezone(&timezone);
    let end = end.with_timezone(&timezone);
    Some(format!(
        "{}, {}–{}",
        start.format("%Y-%m-%d"),
        start.format("%H:%M"),
        end.format("%H:%M")
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        AUTOMATIC_NOTIFICATION_PREFIX, AutomaticNotificationRead,
        automatic_notification_identifier, plan_calendar, plan_read, reconcile_pending,
    };
    use crate::domain::{CalendarEvent, CalendarEventIdentity, CalendarInfo};
    use chrono::{DateTime, Utc};
    use std::collections::{BTreeMap, BTreeSet};

    fn now() -> DateTime<Utc> {
        "2026-12-12T00:00:00Z".parse().unwrap()
    }

    fn calendar(id: &str, defaults: Option<Vec<(&str, i64)>>) -> CalendarInfo {
        CalendarInfo {
            id: id.into(),
            title: "Primary".into(),
            access_role: "owner".into(),
            time_zone_id: Some("Europe/Moscow".into()),
            color_hex: None,
            default_reminders: defaults.map(|items| {
                items
                    .into_iter()
                    .map(|(method, minutes)| crate::domain::GooglePopupReminder {
                        method: method.into(),
                        minutes,
                    })
                    .collect()
            }),
        }
    }

    fn event(id: &str, start: &str, overrides: Option<Vec<(&str, i64)>>) -> CalendarEvent {
        let reminders = overrides.map(|values| crate::domain::GoogleEventReminders {
            use_default: false,
            overrides: values
                .into_iter()
                .map(|(method, minutes)| crate::domain::GooglePopupReminder {
                    method: method.into(),
                    minutes,
                })
                .collect(),
        });
        let reminder_field = reminders
            .as_ref()
            .map(|value| format!(",\"reminders\":{}", serde_json::to_string(value).unwrap()))
            .unwrap_or_default();
        let start = DateTime::parse_from_rfc3339(start).unwrap();
        let end = start + chrono::Duration::minutes(15);
        let start = start.to_rfc3339();
        let end = end.to_rfc3339();
        CalendarEvent::from_api_json(
            &format!(
                r#"{{"id":"{id}","summary":"Review","start":{{"dateTime":"{start}","timeZone":"Europe/Moscow"}},"end":{{"dateTime":"{end}","timeZone":"Europe/Moscow"}}{reminder_field}}}"#
            ),
            "primary",
        )
        .unwrap()
    }

    #[test]
    fn planner_uses_default_popup_offsets_deduplicates_and_preserves_exact_seconds() {
        let calendar = calendar(
            "primary",
            Some(vec![("popup", 10), ("email", 5), ("popup", 10)]),
        );
        let event = event("event-1", "2026-12-13T10:35:30+03:00", Some(vec![]));
        let event = CalendarEvent {
            reminders: Some(crate::domain::GoogleEventReminders {
                use_default: true,
                overrides: vec![],
            }),
            ..event
        };
        let plan = plan_calendar(
            &calendar,
            &[event],
            "account-a",
            now(),
            chrono_tz::Europe::Moscow,
        );
        assert_eq!(plan.requests.len(), 1);
        assert_eq!(
            plan.requests[0].fire_date.to_rfc3339(),
            "2026-12-13T07:25:30+00:00"
        );
        assert_eq!(
            plan.requests[0].subtitle.as_deref(),
            Some("2026-12-13, 10:35–10:50")
        );
        assert_eq!(plan.requests[0].namespace, "account-a");
    }

    #[test]
    fn planner_keeps_only_popup_reminders_inside_the_thirty_day_window() {
        let calendar = calendar("primary", None);
        let event = event(
            "event-1",
            "2027-01-11T06:00:00+03:00",
            Some(vec![("popup", 40_320), ("email", 0)]),
        );
        let event = CalendarEvent {
            reminders: Some(crate::domain::GoogleEventReminders {
                use_default: false,
                overrides: vec![
                    crate::domain::GooglePopupReminder {
                        method: "popup".into(),
                        minutes: 40_320,
                    },
                    crate::domain::GooglePopupReminder {
                        method: "popup".into(),
                        minutes: 40_321,
                    },
                    crate::domain::GooglePopupReminder {
                        method: "email".into(),
                        minutes: 0,
                    },
                    crate::domain::GooglePopupReminder {
                        method: "popup".into(),
                        minutes: 0,
                    },
                ],
            }),
            ..event
        };
        let plan = plan_calendar(
            &calendar,
            &[event],
            "account-a",
            now(),
            chrono_tz::Europe::Moscow,
        );
        assert_eq!(plan.requests.len(), 1);
        assert_eq!(
            plan.requests[0].fire_date.to_rfc3339(),
            "2026-12-14T03:00:00+00:00"
        );
    }

    #[test]
    fn missing_reminder_settings_protect_existing_schedule() {
        let calendar = calendar("primary", None);
        let event = event("event-1", "2026-12-13T10:35:00+03:00", None);
        let plan = plan_calendar(&calendar, &[event], "account-a", now(), chrono_tz::UTC);
        assert_eq!(plan.requests.len(), 0);
        assert!(plan.protected_event_ids.contains(&CalendarEventIdentity {
            calendar_id: "primary".into(),
            event_id: "event-1".into(),
        }));
    }

    #[test]
    fn all_day_cancelled_declined_and_other_calendar_events_are_skipped() {
        let calendar = calendar("primary", Some(vec![("popup", 5)]));
        let timed = event(
            "event-1",
            "2026-12-13T10:35:00+03:00",
            Some(vec![("popup", 5)]),
        );
        let all_day = CalendarEvent::from_api_json(
            r#"{"id":"all-day","summary":"Holiday","start":{"date":"2026-12-13"},"end":{"date":"2026-12-14"},"reminders":{"useDefault":false,"overrides":[{"method":"popup","minutes":5}]}}"#,
            "primary",
        ).unwrap();
        let cancelled = CalendarEvent {
            status: Some("cancelled".into()),
            ..event(
                "cancelled",
                "2026-12-13T10:35:00+03:00",
                Some(vec![("popup", 5)]),
            )
        };
        let declined = CalendarEvent {
            declined_by_current_user: Some(true),
            ..event(
                "declined",
                "2026-12-13T10:35:00+03:00",
                Some(vec![("popup", 5)]),
            )
        };
        let other_calendar = CalendarEvent {
            calendar_id: "other".into(),
            ..timed.clone()
        };
        let plan = plan_calendar(
            &calendar,
            &[timed, all_day, cancelled, declined, other_calendar],
            "account-a",
            now(),
            chrono_tz::UTC,
        );
        assert_eq!(plan.requests.len(), 1);
    }

    #[test]
    fn identifier_matches_the_swift_length_prefixed_identity_algorithm() {
        let identity = CalendarEventIdentity {
            calendar_id: "a:b".into(),
            event_id: "x/1".into(),
        };
        let first = automatic_notification_identifier("account-a", &identity, 15);
        assert!(first.starts_with(AUTOMATIC_NOTIFICATION_PREFIX));
        assert_eq!(first.len(), AUTOMATIC_NOTIFICATION_PREFIX.len() + 64);
        assert_eq!(
            first,
            automatic_notification_identifier("account-a", &identity, 15)
        );
        assert_eq!(
            first,
            "g-calendar.automatic.7188a69f67ba4fb998b2ce37ff3be98f466d8537b97817b32f5fd1afa69794e8"
        );
        assert_ne!(
            first,
            automatic_notification_identifier("account-b", &identity, 15)
        );
        assert_ne!(
            first,
            automatic_notification_identifier("account-a", &identity, 10)
        );
    }

    #[test]
    fn reconciliation_never_prunes_failed_calendars_unknown_settings_or_other_profiles() {
        let primary_calendar = calendar("primary", None);
        let unknown = event("unknown", "2026-12-13T10:35:00+03:00", None);
        let read = AutomaticNotificationRead {
            calendars: vec![primary_calendar, calendar("failed", None)],
            events_by_calendar: BTreeMap::from([("primary".into(), vec![unknown])]),
            failed_calendar_ids: BTreeSet::from(["failed".into()]),
        };
        let pending = vec![
            pending(
                "unknown-id",
                "account-a",
                "primary",
                "unknown",
                "2026-12-13T07:25:00Z",
            ),
            pending(
                "failed-id",
                "account-a",
                "failed",
                "gone",
                "2026-12-13T07:25:00Z",
            ),
            pending(
                "other-id",
                "account-b",
                "primary",
                "gone",
                "2026-12-13T07:25:00Z",
            ),
            pending(
                "removed-calendar",
                "account-a",
                "removed",
                "gone",
                "2026-12-13T07:25:00Z",
            ),
        ];
        let plan = plan_read(&read, "account-a", now(), chrono_tz::UTC);
        let reconciled = reconcile_pending(&read, &plan, &pending, "account-a", now());
        assert_eq!(reconciled.remove_identifiers, vec!["removed-calendar"]);
        assert_eq!(reconciled.failed_calendar_count, 1);
        assert_eq!(reconciled.protected_event_count, 1);
    }

    #[test]
    fn reconciliation_removes_stale_requests_only_for_fully_read_calendars() {
        let calendar = calendar("primary", None);
        let read = AutomaticNotificationRead {
            calendars: vec![calendar],
            events_by_calendar: BTreeMap::from([("primary".into(), vec![])]),
            failed_calendar_ids: BTreeSet::new(),
        };
        let pending = vec![
            pending(
                "stale",
                "account-a",
                "primary",
                "deleted-event",
                "2026-12-13T07:25:00Z",
            ),
            pending(
                "far-future",
                "account-a",
                "primary",
                "far",
                "2027-02-01T07:25:00Z",
            ),
        ];
        let plan = plan_read(&read, "account-a", now(), chrono_tz::UTC);
        let reconciled = reconcile_pending(&read, &plan, &pending, "account-a", now());
        assert_eq!(reconciled.remove_identifiers, vec!["stale"]);
    }

    #[test]
    fn reconciliation_only_upserts_when_a_notification_payload_changes() {
        let calendar = calendar("primary", None);
        let event = event(
            "event-1",
            "2026-12-13T10:35:00+03:00",
            Some(vec![("popup", 10)]),
        );
        let read = AutomaticNotificationRead {
            calendars: vec![calendar],
            events_by_calendar: BTreeMap::from([("primary".into(), vec![event])]),
            failed_calendar_ids: BTreeSet::new(),
        };
        let plan = plan_read(&read, "account-a", now(), chrono_tz::UTC);
        let exact = reconcile_pending(&read, &plan, &plan.requests, "account-a", now());
        assert!(exact.upsert_requests.is_empty());

        let mut stale_payload = plan.requests.clone();
        stale_payload[0].title.push_str(" changed");
        let changed = reconcile_pending(&read, &plan, &stale_payload, "account-a", now());
        assert!(changed.upsert_requests == plan.requests);
    }

    #[test]
    fn notification_center_payload_round_trips_and_rejects_tampered_identity() {
        let calendar = calendar("primary", None);
        let event = event(
            "event-1",
            "2026-12-13T10:35:00+03:00",
            Some(vec![("popup", 10)]),
        );
        let plan = plan_calendar(
            &calendar,
            &[event],
            "account-a",
            now(),
            chrono_tz::Europe::Moscow,
        );
        let expected = &plan.requests[0];
        let native = super::to_notification_request(expected);
        let decoded = super::from_notification_request(&native);
        assert!(decoded.as_ref().is_some_and(|request| request == expected));

        let mut tampered = native;
        tampered
            .metadata
            .insert("workspaceContext".to_owned(), "account-b".to_owned());
        assert!(super::from_notification_request(&tampered).is_none());
    }

    fn pending(
        id: &str,
        namespace: &str,
        calendar_id: &str,
        resource_id: &str,
        fire_date: &str,
    ) -> super::AutomaticNotificationRequest {
        super::AutomaticNotificationRequest {
            identifier: id.into(),
            namespace: namespace.into(),
            calendar_id: calendar_id.into(),
            resource_id: resource_id.into(),
            offset_minutes: 0,
            title: String::new(),
            subtitle: None,
            body: String::new(),
            fire_date: fire_date.parse().unwrap(),
        }
    }
}
