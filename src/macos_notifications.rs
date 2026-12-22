//! Narrow UserNotifications boundary plus deterministic local-event reminder planning.
//!
//! The Apple notification center is main-thread-bound and is deliberately kept
//! out of worker threads. Its completion handlers carry plain Rust values back
//! to the application, which can route them through its normal message channel.

use crate::domain::{CalendarEvent, CalendarEventIdentity};
use crate::local_event_reminders::{LocalEventReminderRecord, LocalEventReminderStoring};
use chrono::{DateTime, SecondsFormat, Utc};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Mutex, MutexGuard};

pub const AUTOMATIC_NOTIFICATION_PREFIX: &str = "g-calendar.automatic.";
pub const TASK_NOTIFICATION_PREFIX: &str = "g-calendar.task.";
pub const EVENT_NOTIFICATION_PREFIX: &str = "g-calendar.event.";
pub const REST_NOTIFICATION_PREFIX: &str = "g-calendar.rest.";
const USER_INFO_REQUEST_KEY: &str = "g-calendar.notificationRequest";

pub type NotificationCompletion<T> = Box<dyn FnOnce(Result<T, NotificationError>) + Send + 'static>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum NotificationAuthorization {
    Authorized,
    Provisional,
    Ephemeral,
    Denied,
    #[default]
    NotDetermined,
    Unknown,
}

impl NotificationAuthorization {
    pub fn allows_scheduling(self) -> bool {
        matches!(self, Self::Authorized | Self::Provisional | Self::Ephemeral)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationSetting {
    Enabled,
    Disabled,
    NotSupported,
    #[default]
    NotQueried,
    Unknown,
}

impl NotificationSetting {
    pub const fn as_identifier(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::NotSupported => "not_supported",
            Self::NotQueried => "not_queried",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationAlertStyle {
    None,
    Banner,
    Alert,
    #[default]
    NotQueried,
    Unknown,
}

impl NotificationAlertStyle {
    pub const fn as_identifier(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Banner => "banner",
            Self::Alert => "alert",
            Self::NotQueried => "not_queried",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NotificationStatus {
    pub authorization: NotificationAuthorization,
    pub pending_count: usize,
    pub delivered_count: usize,
    pub alert_setting: NotificationSetting,
    pub sound_setting: NotificationSetting,
    pub alert_style: NotificationAlertStyle,
    pub foreground_delegate_ready: bool,
}

#[derive(Clone, Eq, PartialEq)]
pub struct PendingNotificationSummary {
    pub identifier: String,
    pub workspace_context: Option<String>,
    pub transport: Option<String>,
}

impl fmt::Debug for PendingNotificationSummary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PendingNotificationSummary")
            .field("identifier", &"[REDACTED]")
            .field("workspace_context", &"[REDACTED]")
            .field("transport", &self.transport)
            .finish()
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRequest {
    pub identifier: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    pub body: String,
    pub fire_date: DateTime<Utc>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

impl fmt::Debug for NotificationRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NotificationRequest")
            .field("identifier", &"[REDACTED]")
            .field("title", &"[REDACTED]")
            .field("subtitle", &self.subtitle.as_ref().map(|_| "[REDACTED]"))
            .field("body", &"[REDACTED]")
            .field("fire_date", &"[REDACTED]")
            .field("metadata", &"[REDACTED]")
            .finish()
    }
}

impl NotificationRequest {
    pub fn validate(&self) -> Result<(), NotificationError> {
        if self.identifier.is_empty() || self.identifier.contains('\0') {
            return Err(NotificationError::InvalidRequest);
        }
        if self.metadata.contains_key(USER_INFO_REQUEST_KEY) {
            return Err(NotificationError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotificationError {
    InvalidRequest,
    MetadataEncoding,
    PersistenceFailure,
    NativeFailure,
}

impl fmt::Display for NotificationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidRequest => "invalid notification request",
            Self::MetadataEncoding => "notification metadata encoding failure",
            Self::PersistenceFailure => "local reminder persistence failure",
            Self::NativeFailure => "macOS notification operation failed",
        })
    }
}

impl std::error::Error for NotificationError {}

/// Platform-neutral notification API. `pending` returns only g-calendar's
/// automatic requests with a valid payload and profile ownership metadata.
pub trait NotificationCenter {
    fn status(&self, completion: NotificationCompletion<NotificationStatus>);
    fn request_permission(&self, completion: NotificationCompletion<bool>);
    fn schedule(&self, request: NotificationRequest, completion: NotificationCompletion<()>);
    fn pending(&self, completion: NotificationCompletion<Vec<NotificationRequest>>);
    /// Reads g-calendar-owned identifiers and raw ownership metadata without
    /// decoding the request payload. This still supports safe cleanup when a
    /// persisted notification payload is corrupt.
    fn pending_owned(&self, completion: NotificationCompletion<Vec<PendingNotificationSummary>>);
    fn pending_identifiers(&self, completion: NotificationCompletion<Vec<String>>);
    /// Cancels pending requests only, preserving delivered notification history.
    fn cancel_pending(&self, identifiers: Vec<String>, completion: NotificationCompletion<()>);
    /// Cancels both pending and delivered entries with this app-owned identifier.
    fn cancel(&self, identifier: String, completion: NotificationCompletion<()>);
}

/// Swift-compatible identifier used by the manual Calendar event reminder flow.
pub fn event_reminder_identifier(
    identity: &CalendarEventIdentity,
) -> Result<String, NotificationError> {
    if identity.calendar_id.is_empty() || identity.event_id.is_empty() {
        return Err(NotificationError::InvalidRequest);
    }
    let key = format!(
        "{}:{}{}:{}",
        identity.calendar_id.len(),
        identity.calendar_id,
        identity.event_id.len(),
        identity.event_id
    );
    let hash = digest(&SHA256, key.as_bytes());
    let mut suffix = String::with_capacity(32);
    for byte in hash.as_ref().iter().take(16) {
        use fmt::Write as _;
        let _ = write!(suffix, "{byte:02x}");
    }
    Ok(format!("{EVENT_NOTIFICATION_PREFIX}{suffix}"))
}

/// Applies the legacy transport prefix while keeping account requests isolated.
pub fn scoped_event_reminder_identifier(
    profile_namespace: &str,
    identity: &CalendarEventIdentity,
) -> Result<String, NotificationError> {
    let identifier = event_reminder_identifier(identity)?;
    if profile_namespace == "gws" {
        return Ok(identifier);
    }
    if profile_namespace.len() != 64
        || !profile_namespace
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(NotificationError::InvalidRequest);
    }
    Ok(format!(
        "{REST_NOTIFICATION_PREFIX}{profile_namespace}.{identifier}"
    ))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EventReminderObservation {
    Present(Box<CalendarEvent>),
    Absent,
    Failed,
}

/// The read boundary records an outcome for each reminder identity. An absent
/// event authorizes metadata deletion only when the exact read succeeded.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EventReminderRead {
    pub observations: HashMap<CalendarEventIdentity, EventReminderObservation>,
    pub authoritative: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EventReminderAction {
    Schedule(NotificationRequest),
    CancelNotification(String),
    CancelAndRemoveMetadata {
        identifier: String,
        identity: CalendarEventIdentity,
    },
}

/// Creates a deterministic reconciliation plan for event reminders stored in
/// one profile-specific local store. Failed or incomplete reads preserve state.
pub fn plan_event_reminder_reconciliation(
    records: &[LocalEventReminderRecord],
    read: &EventReminderRead,
    authorization: NotificationAuthorization,
    profile_namespace: &str,
    now: DateTime<Utc>,
) -> Result<Vec<EventReminderAction>, NotificationError> {
    let mut actions = Vec::new();
    for record in records {
        let Some(observation) = read.observations.get(&record.identity) else {
            continue;
        };
        let identifier = scoped_event_reminder_identifier(profile_namespace, &record.identity)?;
        match observation {
            EventReminderObservation::Failed => continue,
            EventReminderObservation::Absent if read.authoritative => {
                actions.push(EventReminderAction::CancelAndRemoveMetadata {
                    identifier,
                    identity: record.identity.clone(),
                });
            }
            EventReminderObservation::Absent => {}
            EventReminderObservation::Present(event) if event.identity() != record.identity => {
                continue;
            }
            EventReminderObservation::Present(event)
                if event.status.as_deref() == Some("cancelled") =>
            {
                actions.push(EventReminderAction::CancelAndRemoveMetadata {
                    identifier,
                    identity: record.identity.clone(),
                });
            }
            EventReminderObservation::Present(event)
                if !authorization.allows_scheduling()
                    || event.is_all_day()
                    || event.recurring
                    || event.start.instant.is_none()
                    || event.end.instant.is_none()
                    || record.fire_date <= now =>
            {
                actions.push(EventReminderAction::CancelNotification(identifier));
            }
            EventReminderObservation::Present(event) => {
                let mut metadata = BTreeMap::new();
                metadata.insert("kind".to_owned(), "event-reminder".to_owned());
                metadata.insert("workspaceContext".to_owned(), profile_namespace.to_owned());
                metadata.insert(
                    "transport".to_owned(),
                    if profile_namespace == "gws" {
                        "gws"
                    } else {
                        "rest"
                    }
                    .to_owned(),
                );
                metadata.insert("calendarID".to_owned(), record.identity.calendar_id.clone());
                metadata.insert("resourceID".to_owned(), record.identity.event_id.clone());
                let subtitle = Some(record.fire_date.to_rfc3339_opts(SecondsFormat::Secs, true));
                actions.push(EventReminderAction::Schedule(NotificationRequest {
                    identifier,
                    title: event.title.clone(),
                    subtitle,
                    body: "Локальное напоминание".to_owned(),
                    fire_date: record.fire_date,
                    metadata,
                }));
            }
        }
    }
    Ok(actions)
}

/// Persists event reminder metadata before the caller attempts notification
/// scheduling. A later scheduler error therefore cannot erase the user's choice.
pub fn save_event_reminder_metadata(
    store: &dyn LocalEventReminderStoring,
    profile_namespace: &str,
    event: &CalendarEvent,
    fire_date: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<Option<NotificationRequest>, NotificationError> {
    let identity = event.identity();
    let identifier = scoped_event_reminder_identifier(profile_namespace, &identity)?;
    let Some(fire_date) = fire_date else {
        store
            .set(None, &identity)
            .map_err(|_| NotificationError::PersistenceFailure)?;
        return Ok(None);
    };
    if event.is_all_day()
        || event.recurring
        || event.start.instant.is_none()
        || event.end.instant.is_none()
    {
        return Err(NotificationError::InvalidRequest);
    }
    if fire_date <= now || event.status.as_deref() == Some("cancelled") {
        return Err(NotificationError::InvalidRequest);
    }

    let record = LocalEventReminderRecord {
        identity: identity.clone(),
        fire_date,
    };
    store
        .set(Some(record), &identity)
        .map_err(|_| NotificationError::PersistenceFailure)?;

    let metadata = BTreeMap::from([
        ("kind".to_owned(), "event-reminder".to_owned()),
        ("workspaceContext".to_owned(), profile_namespace.to_owned()),
        (
            "transport".to_owned(),
            if profile_namespace == "gws" {
                "gws"
            } else {
                "rest"
            }
            .to_owned(),
        ),
        ("calendarID".to_owned(), identity.calendar_id),
        ("resourceID".to_owned(), identity.event_id),
    ]);
    Ok(Some(NotificationRequest {
        identifier,
        title: event.title.clone(),
        subtitle: Some(fire_date.to_rfc3339_opts(SecondsFormat::Secs, true)),
        body: "Локальное напоминание".to_owned(),
        fire_date,
        metadata,
    }))
}

/// Deterministic fake backend for offline orchestration tests.
#[derive(Default)]
pub struct MemoryNotificationCenter {
    state: Mutex<MemoryNotificationState>,
}

#[derive(Default)]
struct MemoryNotificationState {
    authorization: Option<NotificationAuthorization>,
    permission_granted: bool,
    alert_setting: NotificationSetting,
    sound_setting: NotificationSetting,
    alert_style: NotificationAlertStyle,
    foreground_delegate_ready: bool,
    pending: BTreeMap<String, NotificationRequest>,
    delivered: BTreeMap<String, NotificationRequest>,
    fail_next_schedule: bool,
}

impl MemoryNotificationCenter {
    pub fn set_authorization(&self, authorization: NotificationAuthorization) {
        lock_unpoisoned(&self.state).authorization = Some(authorization);
    }

    pub fn set_status_details(
        &self,
        alert_setting: NotificationSetting,
        sound_setting: NotificationSetting,
        alert_style: NotificationAlertStyle,
        foreground_delegate_ready: bool,
    ) {
        let mut state = lock_unpoisoned(&self.state);
        state.alert_setting = alert_setting;
        state.sound_setting = sound_setting;
        state.alert_style = alert_style;
        state.foreground_delegate_ready = foreground_delegate_ready;
    }

    pub fn set_permission_request_result(&self, granted: bool) {
        lock_unpoisoned(&self.state).permission_granted = granted;
    }

    pub fn fail_next_schedule(&self) {
        lock_unpoisoned(&self.state).fail_next_schedule = true;
    }

    pub fn mark_delivered(&self, request: NotificationRequest) {
        lock_unpoisoned(&self.state)
            .delivered
            .insert(request.identifier.clone(), request);
    }

    fn status_value(&self) -> NotificationStatus {
        let state = lock_unpoisoned(&self.state);
        NotificationStatus {
            authorization: state
                .authorization
                .unwrap_or(NotificationAuthorization::NotDetermined),
            pending_count: state.pending.len(),
            delivered_count: state.delivered.len(),
            alert_setting: state.alert_setting,
            sound_setting: state.sound_setting,
            alert_style: state.alert_style,
            foreground_delegate_ready: state.foreground_delegate_ready,
        }
    }
}

impl NotificationCenter for MemoryNotificationCenter {
    fn status(&self, completion: NotificationCompletion<NotificationStatus>) {
        completion(Ok(self.status_value()));
    }

    fn request_permission(&self, completion: NotificationCompletion<bool>) {
        let mut state = lock_unpoisoned(&self.state);
        let granted = state.permission_granted;
        state.authorization = Some(if granted {
            NotificationAuthorization::Authorized
        } else {
            NotificationAuthorization::Denied
        });
        drop(state);
        completion(Ok(granted));
    }

    fn schedule(&self, request: NotificationRequest, completion: NotificationCompletion<()>) {
        if let Err(error) = request.validate() {
            completion(Err(error));
            return;
        }
        let mut state = lock_unpoisoned(&self.state);
        if state.fail_next_schedule {
            state.fail_next_schedule = false;
            drop(state);
            completion(Err(NotificationError::NativeFailure));
            return;
        }
        state.pending.insert(request.identifier.clone(), request);
        drop(state);
        completion(Ok(()));
    }

    fn pending(&self, completion: NotificationCompletion<Vec<NotificationRequest>>) {
        let mut requests: Vec<_> = lock_unpoisoned(&self.state)
            .pending
            .values()
            .filter(|request| is_owned_automatic_request(request))
            .cloned()
            .collect();
        requests.sort_by(|left, right| left.identifier.cmp(&right.identifier));
        completion(Ok(requests));
    }

    fn pending_identifiers(&self, completion: NotificationCompletion<Vec<String>>) {
        let mut identifiers: Vec<_> = lock_unpoisoned(&self.state)
            .pending
            .keys()
            .filter(|identifier| is_app_notification_identifier(identifier))
            .cloned()
            .collect();
        identifiers.sort();
        completion(Ok(identifiers));
    }

    fn pending_owned(&self, completion: NotificationCompletion<Vec<PendingNotificationSummary>>) {
        let mut summaries: Vec<_> = lock_unpoisoned(&self.state)
            .pending
            .values()
            .filter(|request| is_app_notification_identifier(&request.identifier))
            .map(|request| PendingNotificationSummary {
                identifier: request.identifier.clone(),
                workspace_context: request.metadata.get("workspaceContext").cloned(),
                transport: request.metadata.get("transport").cloned(),
            })
            .collect();
        summaries.sort_by(|left, right| left.identifier.cmp(&right.identifier));
        completion(Ok(summaries));
    }

    fn cancel_pending(&self, identifiers: Vec<String>, completion: NotificationCompletion<()>) {
        if identifiers
            .iter()
            .any(|identifier| !is_app_notification_identifier(identifier))
        {
            completion(Err(NotificationError::InvalidRequest));
            return;
        }
        let mut state = lock_unpoisoned(&self.state);
        for identifier in identifiers {
            state.pending.remove(&identifier);
        }
        drop(state);
        completion(Ok(()));
    }

    fn cancel(&self, identifier: String, completion: NotificationCompletion<()>) {
        if !is_app_notification_identifier(&identifier) {
            completion(Err(NotificationError::InvalidRequest));
            return;
        }
        let mut state = lock_unpoisoned(&self.state);
        state.pending.remove(&identifier);
        state.delivered.remove(&identifier);
        drop(state);
        completion(Ok(()));
    }
}

fn is_owned_automatic_request(request: &NotificationRequest) -> bool {
    request
        .identifier
        .starts_with(AUTOMATIC_NOTIFICATION_PREFIX)
        && request.metadata.contains_key("workspaceContext")
}

fn is_app_notification_identifier(identifier: &str) -> bool {
    [
        AUTOMATIC_NOTIFICATION_PREFIX,
        TASK_NOTIFICATION_PREFIX,
        EVENT_NOTIFICATION_PREFIX,
        REST_NOTIFICATION_PREFIX,
    ]
    .iter()
    .any(|prefix| identifier.starts_with(prefix))
}

#[cfg(target_vendor = "apple")]
mod apple {
    use super::{
        AUTOMATIC_NOTIFICATION_PREFIX, NotificationAlertStyle, NotificationAuthorization,
        NotificationCenter, NotificationCompletion, NotificationError, NotificationRequest,
        NotificationSetting, NotificationStatus, PendingNotificationSummary, USER_INFO_REQUEST_KEY,
        is_app_notification_identifier, is_owned_automatic_request,
    };
    use block2::RcBlock;
    use chrono::{DateTime, Datelike, Timelike, Utc};
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{MainThreadOnly, define_class, msg_send};
    use objc2_foundation::{
        MainThreadMarker, NSArray, NSCalendar, NSCalendarIdentifierGregorian, NSDateComponents,
        NSDictionary, NSError, NSObject, NSObjectProtocol, NSString, NSTimeZone,
    };
    use objc2_user_notifications::{
        UNAlertStyle, UNAuthorizationOptions, UNAuthorizationStatus, UNCalendarNotificationTrigger,
        UNMutableNotificationContent, UNNotification, UNNotificationPresentationOptions,
        UNNotificationRequest, UNNotificationSetting, UNNotificationSettings, UNNotificationSound,
        UNUserNotificationCenter, UNUserNotificationCenterDelegate,
    };
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex, MutexGuard};

    /// Apple UserNotifications adapter. Keep this value on the eframe/main
    /// thread; its Objective-C center is intentionally neither Send nor Sync.
    pub struct MacOSNotificationCenter {
        center: Retained<UNUserNotificationCenter>,
        // UNUserNotificationCenter.delegate is weak, so this strong reference
        // keeps foreground delivery enabled for the adapter's lifetime.
        _foreground_presenter: Retained<ForegroundNotificationPresenter>,
    }

    impl MacOSNotificationCenter {
        pub fn current() -> Self {
            let mtm = MainThreadMarker::new()
                .expect("the UserNotifications adapter must be created on the main thread");
            let center = UNUserNotificationCenter::currentNotificationCenter();
            let foreground_presenter = ForegroundNotificationPresenter::new(mtm);
            center.setDelegate(Some(ProtocolObject::from_ref(&*foreground_presenter)));
            Self {
                center,
                _foreground_presenter: foreground_presenter,
            }
        }
    }

    define_class!(
        // SAFETY:
        // - NSObject has no subclassing requirements that this class violates.
        // - This stateless presenter does not implement Drop or retain itself.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        struct ForegroundNotificationPresenter;

        // SAFETY: NSObjectProtocol has no additional safety requirements.
        unsafe impl NSObjectProtocol for ForegroundNotificationPresenter {}

        // SAFETY: The method signature matches the protocol callback. The
        // implementation only computes immutable options and invokes the
        // provided completion block exactly once.
        #[allow(non_snake_case)]
        unsafe impl UNUserNotificationCenterDelegate for ForegroundNotificationPresenter {
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn userNotificationCenter_willPresentNotification_withCompletionHandler(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                completion_handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                completion_handler.call((foreground_presentation_options(),));
            }
        }
    );

    impl ForegroundNotificationPresenter {
        fn new(mtm: MainThreadMarker) -> Retained<Self> {
            // SAFETY: `Self` is a registered NSObject subclass, `alloc` returns
            // a valid uninitialized instance, and this class does not override
            // NSObject's no-argument init method.
            unsafe { msg_send![Self::alloc(mtm), init] }
        }
    }

    fn foreground_presentation_options() -> UNNotificationPresentationOptions {
        UNNotificationPresentationOptions::Banner
            | UNNotificationPresentationOptions::List
            | UNNotificationPresentationOptions::Sound
    }

    impl NotificationCenter for MacOSNotificationCenter {
        fn status(&self, completion: NotificationCompletion<NotificationStatus>) {
            let state = Arc::new(Mutex::new(StatusParts {
                authorization: None,
                alert_setting: None,
                sound_setting: None,
                alert_style: None,
                foreground_delegate_ready: foreground_delegate_is_current(
                    &self.center,
                    &self._foreground_presenter,
                ),
                pending_count: None,
                delivered_count: None,
                completion: Some(completion),
            }));

            let settings_state = Arc::clone(&state);
            let settings_block = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
                // SAFETY: UserNotifications supplies a live settings object for this callback.
                let settings = unsafe { settings.as_ref() };
                let mut parts = lock_unpoisoned(&settings_state);
                parts.authorization =
                    Some(authorization_from_native(settings.authorizationStatus()));
                parts.alert_setting =
                    Some(notification_setting_from_native(settings.alertSetting()));
                parts.sound_setting =
                    Some(notification_setting_from_native(settings.soundSetting()));
                parts.alert_style = Some(alert_style_from_native(settings.alertStyle()));
                drop(parts);
                finish_status(&settings_state);
            });
            self.center
                .getNotificationSettingsWithCompletionHandler(&settings_block);

            let pending_state = Arc::clone(&state);
            let pending_block =
                RcBlock::new(move |requests: NonNull<NSArray<UNNotificationRequest>>| {
                    // SAFETY: UserNotifications supplies a live array for this callback.
                    let count = unsafe { requests.as_ref() }.len();
                    let mut parts = lock_unpoisoned(&pending_state);
                    parts.pending_count = Some(count);
                    drop(parts);
                    finish_status(&pending_state);
                });
            self.center
                .getPendingNotificationRequestsWithCompletionHandler(&pending_block);

            let delivered_state = Arc::clone(&state);
            let delivered_block =
                RcBlock::new(move |notifications: NonNull<NSArray<UNNotification>>| {
                    // SAFETY: UserNotifications supplies a live array for this callback.
                    let count = unsafe { notifications.as_ref() }.len();
                    let mut parts = lock_unpoisoned(&delivered_state);
                    parts.delivered_count = Some(count);
                    drop(parts);
                    finish_status(&delivered_state);
                });
            self.center
                .getDeliveredNotificationsWithCompletionHandler(&delivered_block);
        }

        fn request_permission(&self, completion: NotificationCompletion<bool>) {
            let completion = completion_slot(completion);
            let block = RcBlock::new(move |granted: Bool, error: *mut NSError| {
                finish_once(
                    &completion,
                    if error.is_null() {
                        Ok(granted.as_bool())
                    } else {
                        Err(NotificationError::NativeFailure)
                    },
                );
            });
            self.center
                .requestAuthorizationWithOptions_completionHandler(
                    UNAuthorizationOptions::Alert
                        | UNAuthorizationOptions::Sound
                        | UNAuthorizationOptions::Badge,
                    &block,
                );
        }

        fn schedule(&self, request: NotificationRequest, completion: NotificationCompletion<()>) {
            if let Err(error) = request.validate() {
                completion(Err(error));
                return;
            }
            let native_request = match make_native_request(&request) {
                Ok(request) => request,
                Err(error) => {
                    completion(Err(error));
                    return;
                }
            };
            let completion = completion_slot(completion);
            let block = RcBlock::new(move |error: *mut NSError| {
                finish_once(
                    &completion,
                    if error.is_null() {
                        Ok(())
                    } else {
                        Err(NotificationError::NativeFailure)
                    },
                );
            });
            self.center
                .addNotificationRequest_withCompletionHandler(&native_request, Some(&block));
        }

        fn pending(&self, completion: NotificationCompletion<Vec<NotificationRequest>>) {
            let completion = completion_slot(completion);
            let block = RcBlock::new(move |requests: NonNull<NSArray<UNNotificationRequest>>| {
                // SAFETY: The array is retained by the callback invocation. We retain each item
                // before producing plain Rust data that may outlive this callback.
                let native_requests = unsafe { requests.as_ref() }.to_vec();
                let mut decoded: Vec<_> = native_requests
                    .iter()
                    .filter_map(decode_owned_automatic_request)
                    .collect();
                decoded.sort_by(|left, right| left.identifier.cmp(&right.identifier));
                finish_once(&completion, Ok(decoded));
            });
            self.center
                .getPendingNotificationRequestsWithCompletionHandler(&block);
        }

        fn pending_identifiers(&self, completion: NotificationCompletion<Vec<String>>) {
            let completion = completion_slot(completion);
            let block = RcBlock::new(move |requests: NonNull<NSArray<UNNotificationRequest>>| {
                // SAFETY: The array is retained by the callback invocation. Each identifier is
                // copied into an owned Rust String before returning.
                let native_requests = unsafe { requests.as_ref() }.to_vec();
                let mut identifiers: Vec<_> = native_requests
                    .iter()
                    .map(|request| request.identifier().to_string())
                    .filter(|identifier| is_app_notification_identifier(identifier))
                    .collect();
                identifiers.sort();
                identifiers.dedup();
                finish_once(&completion, Ok(identifiers));
            });
            self.center
                .getPendingNotificationRequestsWithCompletionHandler(&block);
        }

        fn pending_owned(
            &self,
            completion: NotificationCompletion<Vec<PendingNotificationSummary>>,
        ) {
            let completion = completion_slot(completion);
            let block = RcBlock::new(move |requests: NonNull<NSArray<UNNotificationRequest>>| {
                // SAFETY: UserNotifications keeps the array and each request alive for the
                // callback. Only identifiers and copied string metadata leave this boundary.
                let native_requests = unsafe { requests.as_ref() }.to_vec();
                let mut summaries: Vec<_> = native_requests
                    .iter()
                    .filter_map(|request| {
                        let identifier = request.identifier().to_string();
                        if !is_app_notification_identifier(&identifier) {
                            return None;
                        }
                        let user_info = request.content().userInfo();
                        Some(PendingNotificationSummary {
                            identifier,
                            workspace_context: user_info_string(&user_info, "workspaceContext"),
                            transport: user_info_string(&user_info, "transport"),
                        })
                    })
                    .collect();
                summaries.sort_by(|left, right| left.identifier.cmp(&right.identifier));
                finish_once(&completion, Ok(summaries));
            });
            self.center
                .getPendingNotificationRequestsWithCompletionHandler(&block);
        }

        fn cancel_pending(&self, identifiers: Vec<String>, completion: NotificationCompletion<()>) {
            if identifiers
                .iter()
                .any(|identifier| !is_app_notification_identifier(identifier))
            {
                completion(Err(NotificationError::InvalidRequest));
                return;
            }
            let identifiers = native_identifiers(&identifiers);
            self.center
                .removePendingNotificationRequestsWithIdentifiers(&identifiers);
            completion(Ok(()));
        }

        fn cancel(&self, identifier: String, completion: NotificationCompletion<()>) {
            if !is_app_notification_identifier(&identifier) {
                completion(Err(NotificationError::InvalidRequest));
                return;
            }
            let identifiers = native_identifiers(std::slice::from_ref(&identifier));
            self.center
                .removePendingNotificationRequestsWithIdentifiers(&identifiers);
            self.center
                .removeDeliveredNotificationsWithIdentifiers(&identifiers);
            completion(Ok(()));
        }
    }

    struct StatusParts {
        authorization: Option<NotificationAuthorization>,
        alert_setting: Option<NotificationSetting>,
        sound_setting: Option<NotificationSetting>,
        alert_style: Option<NotificationAlertStyle>,
        foreground_delegate_ready: bool,
        pending_count: Option<usize>,
        delivered_count: Option<usize>,
        completion: Option<NotificationCompletion<NotificationStatus>>,
    }

    fn completion_slot<T>(
        completion: NotificationCompletion<T>,
    ) -> Arc<Mutex<Option<NotificationCompletion<T>>>> {
        Arc::new(Mutex::new(Some(completion)))
    }

    fn finish_once<T>(
        completion: &Arc<Mutex<Option<NotificationCompletion<T>>>>,
        result: Result<T, NotificationError>,
    ) {
        let callback = lock_unpoisoned(completion).take();
        if let Some(callback) = callback {
            callback(result);
        }
    }

    fn finish_status(state: &Arc<Mutex<StatusParts>>) {
        let mut parts = lock_unpoisoned(state);
        let (
            Some(authorization),
            Some(alert_setting),
            Some(sound_setting),
            Some(alert_style),
            Some(pending_count),
            Some(delivered_count),
        ) = (
            parts.authorization,
            parts.alert_setting,
            parts.sound_setting,
            parts.alert_style,
            parts.pending_count,
            parts.delivered_count,
        )
        else {
            return;
        };
        let Some(completion) = parts.completion.take() else {
            return;
        };
        let foreground_delegate_ready = parts.foreground_delegate_ready;
        drop(parts);
        completion(Ok(NotificationStatus {
            authorization,
            pending_count,
            delivered_count,
            alert_setting,
            sound_setting,
            alert_style,
            foreground_delegate_ready,
        }));
    }

    fn foreground_delegate_is_current(
        center: &UNUserNotificationCenter,
        presenter: &ForegroundNotificationPresenter,
    ) -> bool {
        let Some(delegate) = center.delegate() else {
            return false;
        };
        let protocol_delegate: &ProtocolObject<dyn UNUserNotificationCenterDelegate> = &delegate;
        let actual: &AnyObject = <ProtocolObject<dyn UNUserNotificationCenterDelegate> as AsRef<
            AnyObject,
        >>::as_ref(protocol_delegate);
        let expected: &AnyObject = presenter.as_ref();
        super::delegate_is_current(Some(actual), expected)
    }

    fn authorization_from_native(
        authorization: UNAuthorizationStatus,
    ) -> NotificationAuthorization {
        match authorization {
            UNAuthorizationStatus::Authorized => NotificationAuthorization::Authorized,
            UNAuthorizationStatus::Provisional => NotificationAuthorization::Provisional,
            UNAuthorizationStatus::Ephemeral => NotificationAuthorization::Ephemeral,
            UNAuthorizationStatus::Denied => NotificationAuthorization::Denied,
            UNAuthorizationStatus::NotDetermined => NotificationAuthorization::NotDetermined,
            _ => NotificationAuthorization::Unknown,
        }
    }

    fn notification_setting_from_native(setting: UNNotificationSetting) -> NotificationSetting {
        match setting {
            UNNotificationSetting::Enabled => NotificationSetting::Enabled,
            UNNotificationSetting::Disabled => NotificationSetting::Disabled,
            UNNotificationSetting::NotSupported => NotificationSetting::NotSupported,
            _ => NotificationSetting::Unknown,
        }
    }

    fn alert_style_from_native(style: UNAlertStyle) -> NotificationAlertStyle {
        match style {
            UNAlertStyle::None => NotificationAlertStyle::None,
            UNAlertStyle::Banner => NotificationAlertStyle::Banner,
            UNAlertStyle::Alert => NotificationAlertStyle::Alert,
            _ => NotificationAlertStyle::Unknown,
        }
    }

    fn make_native_request(
        request: &NotificationRequest,
    ) -> Result<Retained<UNNotificationRequest>, NotificationError> {
        let serialized =
            serde_json::to_string(request).map_err(|_| NotificationError::MetadataEncoding)?;
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&request.title));
        if let Some(subtitle) = &request.subtitle {
            content.setSubtitle(&NSString::from_str(subtitle));
        }
        content.setBody(&NSString::from_str(&request.body));
        content.setSound(Some(&UNNotificationSound::defaultSound()));

        let mut keys = vec![NSString::from_str(USER_INFO_REQUEST_KEY)];
        let mut values = vec![NSString::from_str(&serialized)];
        if let Some(namespace) = request.metadata.get("workspaceContext") {
            keys.push(NSString::from_str("workspaceContext"));
            values.push(NSString::from_str(namespace));
        }
        if let Some(transport) = request.metadata.get("transport") {
            keys.push(NSString::from_str("transport"));
            values.push(NSString::from_str(transport));
        }
        let key_refs: Vec<&NSString> = keys.iter().map(|value| &**value).collect();
        let value_refs: Vec<&NSString> = values.iter().map(|value| &**value).collect();
        let typed_user_info = NSDictionary::from_slices(&key_refs, &value_refs);
        // SAFETY: Every key and value in this NSDictionary is an NSString, which is an
        // NSObject. The UserNotifications userInfo contract accepts String keys and values.
        let user_info = unsafe { typed_user_info.cast_unchecked::<AnyObject, AnyObject>() };
        // SAFETY: The erased dictionary contains only NSString keys and NSString values.
        unsafe { content.setUserInfo(user_info) };

        let trigger = calendar_trigger(request.fire_date);
        Ok(
            UNNotificationRequest::requestWithIdentifier_content_trigger(
                &NSString::from_str(&request.identifier),
                &content,
                Some(&trigger),
            ),
        )
    }

    fn calendar_trigger(date: DateTime<Utc>) -> Retained<UNCalendarNotificationTrigger> {
        // SAFETY: This is Foundation's static Gregorian calendar identifier.
        let gregorian = unsafe { NSCalendarIdentifierGregorian };
        let calendar = NSCalendar::calendarWithIdentifier(gregorian)
            .expect("Gregorian calendar is available on macOS");
        let time_zone = NSTimeZone::timeZoneForSecondsFromGMT(0);
        calendar.setTimeZone(&time_zone);

        let components = NSDateComponents::new();
        components.setCalendar(Some(&calendar));
        components.setTimeZone(Some(&time_zone));
        components.setYear(date.year() as isize);
        components.setMonth(date.month() as isize);
        components.setDay(date.day() as isize);
        components.setHour(date.hour() as isize);
        components.setMinute(date.minute() as isize);
        components.setSecond(date.second() as isize);
        UNCalendarNotificationTrigger::triggerWithDateMatchingComponents_repeats(&components, false)
    }

    fn decode_owned_automatic_request(
        native: &Retained<UNNotificationRequest>,
    ) -> Option<NotificationRequest> {
        let identifier = native.identifier().to_string();
        if !identifier.starts_with(AUTOMATIC_NOTIFICATION_PREFIX) {
            return None;
        }
        let content = native.content();
        let user_info = content.userInfo();
        let key = NSString::from_str(USER_INFO_REQUEST_KEY);
        let value = user_info.objectForKey(&key)?;
        let serialized = value.downcast_ref::<NSString>()?.to_string();
        let request = serde_json::from_str::<NotificationRequest>(&serialized).ok()?;
        (request.identifier == identifier && is_owned_automatic_request(&request))
            .then_some(request)
    }

    fn user_info_string(user_info: &NSDictionary, key: &str) -> Option<String> {
        let key = NSString::from_str(key);
        let value = user_info.objectForKey(&key)?;
        Some(value.downcast_ref::<NSString>()?.to_string())
    }

    fn native_identifiers(identifiers: &[String]) -> Retained<NSArray<NSString>> {
        let values: Vec<_> = identifiers
            .iter()
            .map(|identifier| NSString::from_str(identifier))
            .collect();
        NSArray::from_retained_slice(&values)
    }

    fn lock_unpoisoned<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
        lock.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(test)]
    mod tests {
        use super::{
            UNAlertStyle, UNNotificationPresentationOptions, UNNotificationSetting,
            alert_style_from_native, foreground_presentation_options,
            notification_setting_from_native,
        };
        use crate::macos_notifications::{NotificationAlertStyle, NotificationSetting};

        #[test]
        fn foreground_delivery_presents_banner_list_and_sound_only() {
            assert_eq!(
                foreground_presentation_options(),
                UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List
                    | UNNotificationPresentationOptions::Sound
            );
        }

        #[test]
        fn maps_native_notification_settings_to_stable_values() {
            assert_eq!(
                notification_setting_from_native(UNNotificationSetting::Enabled),
                NotificationSetting::Enabled
            );
            assert_eq!(
                notification_setting_from_native(UNNotificationSetting::Disabled),
                NotificationSetting::Disabled
            );
            assert_eq!(
                notification_setting_from_native(UNNotificationSetting::NotSupported),
                NotificationSetting::NotSupported
            );
            assert_eq!(
                notification_setting_from_native(UNNotificationSetting(99)),
                NotificationSetting::Unknown
            );
        }

        #[test]
        fn maps_native_alert_styles_to_stable_values() {
            assert_eq!(
                alert_style_from_native(UNAlertStyle::None),
                NotificationAlertStyle::None
            );
            assert_eq!(
                alert_style_from_native(UNAlertStyle::Banner),
                NotificationAlertStyle::Banner
            );
            assert_eq!(
                alert_style_from_native(UNAlertStyle::Alert),
                NotificationAlertStyle::Alert
            );
            assert_eq!(
                alert_style_from_native(UNAlertStyle(99)),
                NotificationAlertStyle::Unknown
            );
        }
    }
}

#[cfg(target_vendor = "apple")]
pub use apple::MacOSNotificationCenter;

fn delegate_is_current<T>(actual: Option<&T>, expected: &T) -> bool {
    actual.is_some_and(|actual| std::ptr::eq(actual, expected))
}

fn lock_unpoisoned<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::{
        AUTOMATIC_NOTIFICATION_PREFIX, EVENT_NOTIFICATION_PREFIX, EventReminderAction,
        EventReminderObservation, EventReminderRead, MemoryNotificationCenter,
        NotificationAlertStyle, NotificationAuthorization, NotificationCenter, NotificationError,
        NotificationRequest, NotificationSetting, PendingNotificationSummary,
        TASK_NOTIFICATION_PREFIX, delegate_is_current, event_reminder_identifier,
        plan_event_reminder_reconciliation, save_event_reminder_metadata,
        scoped_event_reminder_identifier,
    };
    use crate::domain::{CalendarEvent, CalendarEventIdentity};
    use crate::local_event_reminders::{
        LocalEventReminderRecord, LocalEventReminderStoring, MemoryLocalEventReminderStore,
    };
    use chrono::{DateTime, Utc};
    use std::collections::{BTreeMap, HashMap};
    use std::sync::{Arc, Mutex};

    fn now() -> DateTime<Utc> {
        "2026-12-12T10:00:00Z".parse().unwrap()
    }

    #[test]
    fn notification_status_identifiers_match_swift_settings_values() {
        assert_eq!(NotificationSetting::Enabled.as_identifier(), "enabled");
        assert_eq!(NotificationSetting::Disabled.as_identifier(), "disabled");
        assert_eq!(
            NotificationSetting::NotSupported.as_identifier(),
            "not_supported"
        );
        assert_eq!(
            NotificationSetting::NotQueried.as_identifier(),
            "not_queried"
        );
        assert_eq!(NotificationSetting::Unknown.as_identifier(), "unknown");
        assert_eq!(NotificationAlertStyle::None.as_identifier(), "none");
        assert_eq!(NotificationAlertStyle::Banner.as_identifier(), "banner");
        assert_eq!(NotificationAlertStyle::Alert.as_identifier(), "alert");
        assert_eq!(
            NotificationAlertStyle::NotQueried.as_identifier(),
            "not_queried"
        );
        assert_eq!(NotificationAlertStyle::Unknown.as_identifier(), "unknown");
    }

    #[test]
    fn memory_notification_status_has_deterministic_settings_and_readiness() {
        let center = MemoryNotificationCenter::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        center.status(Box::new(move |result| sender.send(result).unwrap()));
        let default = receiver.try_recv().unwrap().unwrap();
        assert_eq!(default.alert_setting, NotificationSetting::NotQueried);
        assert_eq!(default.sound_setting, NotificationSetting::NotQueried);
        assert_eq!(default.alert_style, NotificationAlertStyle::NotQueried);
        assert!(!default.foreground_delegate_ready);

        center.set_status_details(
            NotificationSetting::Enabled,
            NotificationSetting::Disabled,
            NotificationAlertStyle::Banner,
            true,
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        center.status(Box::new(move |result| sender.send(result).unwrap()));
        let ready = receiver.try_recv().unwrap().unwrap();
        assert_eq!(ready.alert_setting, NotificationSetting::Enabled);
        assert_eq!(ready.sound_setting, NotificationSetting::Disabled);
        assert_eq!(ready.alert_style, NotificationAlertStyle::Banner);
        assert!(ready.foreground_delegate_ready);

        center.set_status_details(
            NotificationSetting::NotSupported,
            NotificationSetting::NotQueried,
            NotificationAlertStyle::Unknown,
            false,
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        center.status(Box::new(move |result| sender.send(result).unwrap()));
        let not_ready = receiver.try_recv().unwrap().unwrap();
        assert_eq!(not_ready.alert_setting, NotificationSetting::NotSupported);
        assert_eq!(not_ready.sound_setting, NotificationSetting::NotQueried);
        assert_eq!(not_ready.alert_style, NotificationAlertStyle::Unknown);
        assert!(!not_ready.foreground_delegate_ready);
    }

    #[test]
    fn foreground_delegate_readiness_checks_identity_not_value_equality() {
        let expected = 1;
        let other_same_value = 1;

        assert!(delegate_is_current(Some(&expected), &expected));
        assert!(!delegate_is_current(Some(&other_same_value), &expected));
        assert!(!delegate_is_current(None, &expected));
    }

    fn identity(calendar_id: &str, event_id: &str) -> CalendarEventIdentity {
        CalendarEventIdentity {
            calendar_id: calendar_id.to_owned(),
            event_id: event_id.to_owned(),
        }
    }

    fn event(id: &str, start: &str, recurring: bool) -> CalendarEvent {
        CalendarEvent::from_api_json(
            &format!(
                r#"{{"id":"{id}","summary":"Review","start":{{"dateTime":"{start}"}},"end":{{"dateTime":"2026-12-12T12:00:00Z"}},"recurrence":{}}}"#,
                if recurring { "[\"RRULE:FREQ=DAILY\"]" } else { "[]" }
            ),
            "primary",
        )
        .unwrap()
    }

    fn record(
        identity: CalendarEventIdentity,
        fire_date: DateTime<Utc>,
    ) -> LocalEventReminderRecord {
        LocalEventReminderRecord {
            identity,
            fire_date,
        }
    }

    fn notification(identifier: &str) -> NotificationRequest {
        NotificationRequest {
            identifier: identifier.to_owned(),
            title: "Review".to_owned(),
            subtitle: None,
            body: "Local reminder".to_owned(),
            fire_date: "2026-12-12T11:00:00Z".parse().unwrap(),
            metadata: BTreeMap::from([("workspaceContext".into(), "account-a".into())]),
        }
    }

    #[test]
    fn manual_event_identifier_matches_swift_utf8_stable_key_digest() {
        assert_eq!(
            event_reminder_identifier(&identity("primary", "event-1")).unwrap(),
            "g-calendar.event.bc63940dd409aaf8d01c551d4de99819"
        );
        assert_eq!(
            event_reminder_identifier(&identity("日历", "事件-a")).unwrap(),
            "g-calendar.event.b6f71cb85b49eb09d0ed99b67fa1ce46"
        );
    }

    #[test]
    fn rest_profiles_do_not_share_manual_notification_identifiers() {
        let identity = identity("primary", "event-1");
        let profile_a = "a".repeat(64);
        let profile_b = "b".repeat(64);
        assert_ne!(
            scoped_event_reminder_identifier(&profile_a, &identity).unwrap(),
            scoped_event_reminder_identifier(&profile_b, &identity).unwrap()
        );
        assert_eq!(
            scoped_event_reminder_identifier("gws", &identity).unwrap(),
            event_reminder_identifier(&identity).unwrap()
        );
    }

    #[test]
    fn reconcile_schedules_only_extant_timed_nonrecurring_future_events() {
        let fire_date = "2026-12-12T11:30:45Z".parse().unwrap();
        let valid_identity = identity("primary", "valid");
        let recurring_identity = identity("primary", "series");
        let all_day_identity = identity("primary", "all-day");
        let absent_identity = identity("primary", "absent");
        let records = vec![
            record(valid_identity.clone(), fire_date),
            record(recurring_identity.clone(), fire_date),
            record(all_day_identity.clone(), fire_date),
            record(absent_identity.clone(), fire_date),
        ];
        let mut read = EventReminderRead {
            authoritative: true,
            ..EventReminderRead::default()
        };
        read.observations.insert(
            valid_identity,
            EventReminderObservation::Present(Box::new(event(
                "valid",
                "2026-12-12T12:00:00Z",
                false,
            ))),
        );
        read.observations.insert(
            recurring_identity,
            EventReminderObservation::Present(Box::new(event(
                "series",
                "2026-12-12T12:00:00Z",
                true,
            ))),
        );
        read.observations.insert(
            all_day_identity,
            EventReminderObservation::Present(Box::new(
                CalendarEvent::from_api_json(
                    r#"{"id":"all-day","summary":"Review","start":{"date":"2026-12-12"},"end":{"date":"2026-12-13"}}"#,
                    "primary",
                )
                .unwrap(),
            )),
        );
        read.observations
            .insert(absent_identity.clone(), EventReminderObservation::Absent);

        let actions = plan_event_reminder_reconciliation(
            &records,
            &read,
            NotificationAuthorization::Authorized,
            "gws",
            now(),
        )
        .unwrap();
        assert!(matches!(actions[0], EventReminderAction::Schedule(_)));
        let EventReminderAction::Schedule(request) = &actions[0] else {
            unreachable!();
        };
        assert_eq!(request.fire_date, fire_date);
        assert_eq!(request.fire_date.to_rfc3339(), "2026-12-12T11:30:45+00:00");
        assert_eq!(
            actions[1],
            EventReminderAction::CancelNotification(
                "g-calendar.event.1f0d0c8c190f73f85b8fb2a24c46e747".into()
            )
        );
        assert_eq!(
            actions[2],
            EventReminderAction::CancelNotification(
                "g-calendar.event.085c2ec9250b0cc8974993600eb938b7".into()
            )
        );
        assert_eq!(
            actions[3],
            EventReminderAction::CancelAndRemoveMetadata {
                identifier: event_reminder_identifier(&absent_identity).unwrap(),
                identity: absent_identity,
            }
        );
    }

    #[test]
    fn incomplete_or_failed_reads_never_prune_local_event_metadata() {
        let identity = identity("primary", "event");
        let records = vec![record(
            identity.clone(),
            now() + chrono::Duration::minutes(10),
        )];
        for read in [
            EventReminderRead {
                observations: HashMap::new(),
                authoritative: false,
            },
            EventReminderRead {
                observations: [(identity.clone(), EventReminderObservation::Absent)]
                    .into_iter()
                    .collect(),
                authoritative: false,
            },
            EventReminderRead {
                observations: [(identity.clone(), EventReminderObservation::Absent)]
                    .into_iter()
                    .collect(),
                authoritative: true,
            },
            EventReminderRead {
                observations: [(identity.clone(), EventReminderObservation::Failed)]
                    .into_iter()
                    .collect(),
                authoritative: true,
            },
        ] {
            let actions = plan_event_reminder_reconciliation(
                &records,
                &read,
                NotificationAuthorization::Authorized,
                "gws",
                now(),
            )
            .unwrap();
            if read.authoritative
                && matches!(
                    read.observations.get(&identity),
                    Some(EventReminderObservation::Absent)
                )
            {
                assert!(matches!(
                    actions.as_slice(),
                    [EventReminderAction::CancelAndRemoveMetadata { .. }]
                ));
            } else {
                assert!(actions.is_empty());
            }
        }
    }

    #[test]
    fn scheduler_failure_does_not_erase_previously_saved_event_reminder_metadata() {
        let store = MemoryLocalEventReminderStore::default();
        let event = event("event-1", "2026-12-12T12:00:00Z", false);
        let fire_date = "2026-12-12T11:30:45Z".parse().unwrap();
        let request = save_event_reminder_metadata(&store, "gws", &event, Some(fire_date), now())
            .unwrap()
            .unwrap();
        let saved = store.record(&event.identity()).unwrap().unwrap();
        assert_eq!(saved.fire_date, fire_date);

        let notifications = MemoryNotificationCenter::default();
        notifications.fail_next_schedule();
        let outcome = Arc::new(Mutex::new(None));
        let result = Arc::clone(&outcome);
        notifications.schedule(
            request,
            Box::new(move |value| *result.lock().unwrap() = Some(value)),
        );
        assert_eq!(
            *outcome.lock().unwrap(),
            Some(Err(NotificationError::NativeFailure))
        );
        assert_eq!(
            store.record(&event.identity()).unwrap().unwrap().fire_date,
            fire_date
        );
    }

    #[test]
    fn fake_center_cancels_pending_only_or_pending_and_delivered_as_requested() {
        let center = MemoryNotificationCenter::default();
        let event_request = notification(&format!("{EVENT_NOTIFICATION_PREFIX}example"));
        let task_request = notification(&format!("{TASK_NOTIFICATION_PREFIX}example"));
        center.mark_delivered(event_request.clone());
        center.schedule(
            task_request.clone(),
            Box::new(|result| assert!(result.is_ok())),
        );
        center.schedule(
            event_request.clone(),
            Box::new(|result| assert!(result.is_ok())),
        );

        center.cancel_pending(
            vec![task_request.identifier.clone()],
            Box::new(|result| assert!(result.is_ok())),
        );
        let status = Arc::new(Mutex::new(None));
        let status_result = Arc::clone(&status);
        center.status(Box::new(move |result| {
            *status_result.lock().unwrap() = result.ok()
        }));
        assert_eq!(status.lock().unwrap().as_ref().unwrap().pending_count, 1);
        assert_eq!(center.status_value().delivered_count, 1);

        center.cancel(
            event_request.identifier,
            Box::new(|result| assert!(result.is_ok())),
        );
        assert_eq!(center.status_value().pending_count, 0);
        assert_eq!(center.status_value().delivered_count, 0);
    }

    #[test]
    fn fake_pending_filters_to_namespaced_automatic_requests() {
        let center = MemoryNotificationCenter::default();
        let automatic_id = format!("{AUTOMATIC_NOTIFICATION_PREFIX}hash");
        let automatic = notification(&automatic_id);
        let without_context = NotificationRequest {
            metadata: BTreeMap::new(),
            ..notification(&format!("{AUTOMATIC_NOTIFICATION_PREFIX}unowned"))
        };
        center.schedule(
            automatic.clone(),
            Box::new(|result| assert!(result.is_ok())),
        );
        center.schedule(without_context, Box::new(|result| assert!(result.is_ok())));
        center.schedule(
            notification(&format!("{EVENT_NOTIFICATION_PREFIX}manual")),
            Box::new(|result| assert!(result.is_ok())),
        );

        let pending = Arc::new(Mutex::new(None));
        let pending_result = Arc::clone(&pending);
        center.pending(Box::new(move |result| {
            *pending_result.lock().unwrap() = result.ok()
        }));
        assert_eq!(pending.lock().unwrap().as_ref(), Some(&vec![automatic]));
        let identifiers = Arc::new(Mutex::new(None));
        let identifier_result = Arc::clone(&identifiers);
        center.pending_identifiers(Box::new(move |result| {
            *identifier_result.lock().unwrap() = result.ok()
        }));
        assert_eq!(identifiers.lock().unwrap().as_ref().unwrap().len(), 3);

        let owned = Arc::new(Mutex::new(None));
        let owned_result = Arc::clone(&owned);
        center.pending_owned(Box::new(move |result| {
            *owned_result.lock().unwrap() = result.ok()
        }));
        let summaries = owned.lock().unwrap().clone().unwrap();
        assert!(summaries.contains(&PendingNotificationSummary {
            identifier: automatic_id,
            workspace_context: Some("account-a".into()),
            transport: None,
        }));
        assert_eq!(summaries.len(), 3);
    }

    #[test]
    fn notification_payload_round_trip_preserves_fractional_date_and_redacts_debug() {
        let mut request = notification(&format!("{AUTOMATIC_NOTIFICATION_PREFIX}hash"));
        request.title = "Private event title".to_owned();
        request
            .metadata
            .insert("resourceID".into(), "private-event-id".into());
        request.fire_date = "2026-12-12T11:30:45.123456789Z".parse().unwrap();

        let encoded = serde_json::to_string(&request).unwrap();
        let decoded: NotificationRequest = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, request);
        assert_eq!(decoded.fire_date, request.fire_date);

        let debug = format!("{request:?}");
        assert!(!debug.contains("Private event title"));
        assert!(!debug.contains("private-event-id"));
    }
}
