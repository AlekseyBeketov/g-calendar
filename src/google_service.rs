//! Complete, typed read collections for Google Calendar and Tasks.
//!
//! The service owns the request shapes and pagination boundary. It publishes
//! values only after every page has been fetched and decoded successfully.

use crate::calendar_ranges::CalendarDateRange;
use crate::domain::{CalendarEvent, CalendarInfo, GoogleTask, ModelError, TaskList};
use crate::google_request::{GoogleOperation, GoogleRequest};
use crate::google_runner::{
    GoogleRESTRunner, GoogleRunnerError, ProcessResult, ReadCancellation, RunnerClock,
};
use crate::pagination::{PageCollector, PaginationError, response_items, response_next_page_token};
use chrono::SecondsFormat;
#[cfg(target_vendor = "apple")]
use objc2_foundation::{NSComparisonResult, NSString};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::fmt;
use std::time::{Duration, Instant};

const COLLECTION_TIMEOUT: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const RESPONSE_LIMIT: usize = 2 * 1_024 * 1_024;

/// A fakeable execution boundary used by the typed Google read service.
pub trait GoogleRequestExecutor: Send + Sync {
    fn execute(
        &self,
        request: &GoogleRequest,
        timeout: Duration,
        output_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<ProcessResult, GoogleRunnerError>;
}

impl GoogleRequestExecutor for GoogleRESTRunner<'_> {
    fn execute(
        &self,
        request: &GoogleRequest,
        timeout: Duration,
        output_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<ProcessResult, GoogleRunnerError> {
        self.run(request, timeout, output_limit, cancellation)
    }
}

/// Safe failures from a Google read collection. API bodies and malformed JSON
/// are never included in the error value or its display text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GoogleReadError {
    InvalidInput(&'static str),
    Cancelled,
    DeadlineExceeded,
    Runner(GoogleRunnerError),
    ApiStatus(u16),
    ApiFailure,
    ResponseTooLarge,
    InvalidResponse(&'static str),
    Pagination(PaginationError),
}

impl fmt::Display for GoogleReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(field) => write!(formatter, "invalid Google read input: {field}"),
            Self::Cancelled => formatter.write_str("Google read was cancelled"),
            Self::DeadlineExceeded => formatter.write_str("Google read deadline expired"),
            Self::Runner(error) => fmt::Display::fmt(error, formatter),
            Self::ApiStatus(status) => write!(formatter, "Google API returned HTTP {status}"),
            Self::ApiFailure => formatter.write_str("Google API read failed"),
            Self::ResponseTooLarge => {
                formatter.write_str("Google response exceeded the size limit")
            }
            Self::InvalidResponse(code) => write!(formatter, "invalid Google response: {code}"),
            Self::Pagination(error) => fmt::Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for GoogleReadError {}

impl From<GoogleRunnerError> for GoogleReadError {
    fn from(error: GoogleRunnerError) -> Self {
        Self::Runner(error)
    }
}

impl From<PaginationError> for GoogleReadError {
    fn from(error: PaginationError) -> Self {
        Self::Pagination(error)
    }
}

/// Reads complete Google resource collections using the established REST
/// runner, one deadline per collection, and bounded per-page responses.
pub struct GoogleReadService<'a> {
    executor: &'a dyn GoogleRequestExecutor,
    clock: &'a dyn RunnerClock,
}

impl<'a> GoogleReadService<'a> {
    pub fn new(executor: &'a dyn GoogleRequestExecutor, clock: &'a dyn RunnerClock) -> Self {
        Self { executor, clock }
    }

    /// Fetches every page of the user's calendar list.
    pub fn calendars(
        &self,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<Vec<CalendarInfo>, GoogleReadError> {
        let calendars = self.collect_pages(
            GoogleOperation::CalendarList,
            "calendarList",
            json!({"maxResults": 250}),
            cancellation,
            |value| CalendarInfo::decode_api(value).map_err(map_model_error),
        )?;
        Ok(order_calendars(calendars))
    }

    /// Fetches every page of the user's task-list collection.
    pub fn task_lists(
        &self,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<Vec<TaskList>, GoogleReadError> {
        self.collect_pages(
            GoogleOperation::TaskListsList,
            "taskLists",
            json!({"maxResults": 100}),
            cancellation,
            |value| TaskList::decode_api(value).map_err(map_model_error),
        )
    }

    /// Fetches expanded event instances for a half-open date range.
    pub fn events(
        &self,
        calendar_id: &str,
        range: &CalendarDateRange,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<Vec<CalendarEvent>, GoogleReadError> {
        if range.start >= range.end_exclusive {
            return Err(GoogleReadError::InvalidInput("date_range"));
        }

        let params = json!({
            "calendarId": calendar_id,
            "timeMin": range.start.to_rfc3339_opts(SecondsFormat::Millis, true),
            "timeMax": range.end_exclusive.to_rfc3339_opts(SecondsFormat::Millis, true),
            "timeZone": range.time_zone.name(),
            "singleEvents": true,
            "orderBy": "startTime",
            "maxResults": 250,
        });
        self.collect_pages(
            GoogleOperation::EventsList,
            "events",
            params,
            cancellation,
            |value| CalendarEvent::decode_api(value, calendar_id).map_err(map_model_error),
        )
    }

    /// Fetches every task page, including completed and hidden tasks, while
    /// excluding deleted tasks as the Swift client does.
    pub fn tasks(
        &self,
        task_list_id: &str,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<Vec<GoogleTask>, GoogleReadError> {
        let params = json!({
            "tasklist": task_list_id,
            "showCompleted": true,
            "showHidden": true,
            "showDeleted": false,
            "maxResults": 100,
        });
        self.collect_pages(
            GoogleOperation::TasksList,
            "tasks",
            params,
            cancellation,
            |value| GoogleTask::decode_api(value, task_list_id).map_err(map_model_error),
        )
    }

    fn collect_pages<T>(
        &self,
        operation: GoogleOperation,
        operation_name: &'static str,
        params: Value,
        cancellation: Option<&dyn ReadCancellation>,
        decode: impl Fn(&Value) -> Result<T, GoogleReadError>,
    ) -> Result<Vec<T>, GoogleReadError> {
        let Some(params) = params.as_object() else {
            return Err(GoogleReadError::InvalidInput("request_parameters"));
        };
        let start = self.clock.monotonic_now();
        let deadline = start
            .checked_add(COLLECTION_TIMEOUT)
            .ok_or(GoogleReadError::DeadlineExceeded)?;
        let mut pages = PageCollector::new();
        let mut page_token: Option<String> = None;

        loop {
            check_cancellation(cancellation)?;
            let remaining = remaining_until(self.clock.monotonic_now(), deadline)
                .ok_or(GoogleReadError::DeadlineExceeded)?;
            let timeout = REQUEST_TIMEOUT.min(remaining);

            let mut page_params = params.clone();
            if let Some(token) = &page_token {
                page_params.insert("pageToken".to_owned(), Value::String(token.clone()));
            }
            let request = GoogleRequest::new(operation, Value::Object(page_params), None);
            let result = self
                .executor
                .execute(&request, timeout, RESPONSE_LIMIT, cancellation)?;

            check_cancellation(cancellation)?;
            if remaining_until(self.clock.monotonic_now(), deadline).is_none() {
                return Err(GoogleReadError::DeadlineExceeded);
            }
            if result.exit_code != 0 {
                return Err(safe_api_failure(&result));
            }
            if result.stdout.len() > RESPONSE_LIMIT {
                return Err(GoogleReadError::ResponseTooLarge);
            }

            let response: Value = serde_json::from_slice(&result.stdout)
                .map_err(|_| GoogleReadError::InvalidResponse("json"))?;
            let raw_items = response_items(&response, operation_name)?;
            let items = raw_items
                .iter()
                .map(&decode)
                .collect::<Result<Vec<_>, _>>()?;
            let next_token = response_next_page_token(&response);

            check_cancellation(cancellation)?;
            if remaining_until(self.clock.monotonic_now(), deadline).is_none() {
                return Err(GoogleReadError::DeadlineExceeded);
            }

            page_token = pages.push_page(items, next_token, operation_name)?;
            if page_token.is_none() {
                return pages.finish().map_err(GoogleReadError::from);
            }
        }
    }
}

fn order_calendars(calendars: Vec<CalendarInfo>) -> Vec<CalendarInfo> {
    #[cfg(target_vendor = "apple")]
    {
        // Foundation is the behavioral reference for Swift's
        // `CalendarNavigation.sorted`; prepare each title once per sort.
        let mut prepared: Vec<_> = calendars
            .into_iter()
            .map(|calendar| {
                let title = NSString::from_str(&calendar.title);
                (calendar, title)
            })
            .collect();
        prepared.sort_by(|(left, left_title), (right, right_title)| {
            writable_first(left, right)
                .then_with(|| foundation_ordering(left_title.localizedStandardCompare(right_title)))
                .then_with(|| left.id.cmp(&right.id))
        });
        prepared.into_iter().map(|(calendar, _)| calendar).collect()
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        let mut calendars = calendars;
        calendars.sort_by(|left, right| {
            writable_first(left, right)
                .then_with(|| left.title.to_lowercase().cmp(&right.title.to_lowercase()))
                .then_with(|| left.id.cmp(&right.id))
        });
        calendars
    }
}

fn writable_first(left: &CalendarInfo, right: &CalendarInfo) -> Ordering {
    match (left.is_writable(), right.is_writable()) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => Ordering::Equal,
    }
}

#[cfg(target_vendor = "apple")]
fn foundation_ordering(result: NSComparisonResult) -> Ordering {
    match result {
        NSComparisonResult::Ascending => Ordering::Less,
        NSComparisonResult::Same => Ordering::Equal,
        NSComparisonResult::Descending => Ordering::Greater,
    }
}

fn check_cancellation(cancellation: Option<&dyn ReadCancellation>) -> Result<(), GoogleReadError> {
    if cancellation.is_some_and(|cancellation| cancellation.check().is_err()) {
        return Err(GoogleReadError::Cancelled);
    }
    Ok(())
}

fn remaining_until(now: Instant, deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(now)
        .filter(|remaining| !remaining.is_zero())
}

fn map_model_error(error: ModelError) -> GoogleReadError {
    match error {
        ModelError::InvalidResponse(code) => GoogleReadError::InvalidResponse(code),
        ModelError::Json(_) => GoogleReadError::InvalidResponse("json"),
    }
}

fn safe_api_failure(result: &ProcessResult) -> GoogleReadError {
    let status = serde_json::from_slice::<Value>(&result.stderr)
        .ok()
        .and_then(|value| value.get("error")?.get("code")?.as_u64())
        .and_then(|code| u16::try_from(code).ok())
        .filter(|code| (100..=599).contains(code));
    status.map_or(GoogleReadError::ApiFailure, GoogleReadError::ApiStatus)
}

#[cfg(test)]
mod tests {
    use super::{
        COLLECTION_TIMEOUT, GoogleReadError, GoogleReadService, GoogleRequestExecutor,
        REQUEST_TIMEOUT, RESPONSE_LIMIT,
    };
    use crate::calendar_ranges::CalendarDateRange;
    use crate::domain::{CalendarEventIdentity, CalendarInfo, TaskSelectionIdentity};
    use crate::google_request::{GoogleOperation, GoogleRequest, GoogleRequestBuilder};
    use crate::google_runner::{
        CancellationError, GoogleRunnerError, ProcessResult, ReadCancellation, RunnerClock,
    };
    use crate::pagination::MAX_PAGES;
    use chrono::{DateTime, Utc};
    use chrono_tz::Tz;
    use serde_json::{Value, json};
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use url::Url;

    struct FakeClock {
        now: Mutex<Instant>,
    }

    impl Default for FakeClock {
        fn default() -> Self {
            Self {
                now: Mutex::new(Instant::now()),
            }
        }
    }

    impl FakeClock {
        fn advance(&self, duration: Duration) {
            let mut now = self.now.lock().unwrap();
            *now = now
                .checked_add(duration)
                .expect("test time remains representable");
        }
    }

    impl RunnerClock for FakeClock {
        fn monotonic_now(&self) -> Instant {
            *self.now.lock().unwrap()
        }

        fn wall_now(&self) -> SystemTime {
            UNIX_EPOCH
        }

        fn sleep(&self, duration: Duration) {
            self.advance(duration);
        }
    }

    struct PlannedResponse {
        result: Result<ProcessResult, GoogleRunnerError>,
        elapsed: Duration,
        cancel_after: Option<Arc<AtomicBool>>,
    }

    impl PlannedResponse {
        fn json(value: Value) -> Self {
            Self {
                result: Ok(ProcessResult {
                    exit_code: 0,
                    stdout: serde_json::to_vec(&value).unwrap(),
                    stderr: Vec::new(),
                }),
                elapsed: Duration::ZERO,
                cancel_after: None,
            }
        }

        fn with_elapsed(mut self, elapsed: Duration) -> Self {
            self.elapsed = elapsed;
            self
        }

        fn cancel_after(mut self, cancellation: Arc<AtomicBool>) -> Self {
            self.cancel_after = Some(cancellation);
            self
        }

        fn failed(stderr: &[u8]) -> Self {
            Self {
                result: Ok(ProcessResult {
                    exit_code: 1,
                    stdout: Vec::new(),
                    stderr: stderr.to_vec(),
                }),
                elapsed: Duration::ZERO,
                cancel_after: None,
            }
        }
    }

    #[derive(Clone, Debug)]
    struct RequestRecord {
        operation: GoogleOperation,
        path: String,
        query: BTreeMap<String, String>,
        timeout: Duration,
        output_limit: usize,
        cancellation_forwarded: bool,
    }

    struct FakeExecutor {
        responses: Mutex<VecDeque<PlannedResponse>>,
        requests: Mutex<Vec<RequestRecord>>,
        clock: Arc<FakeClock>,
    }

    impl FakeExecutor {
        fn new(clock: Arc<FakeClock>, responses: Vec<PlannedResponse>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                requests: Mutex::new(Vec::new()),
                clock,
            }
        }

        fn records(&self) -> Vec<RequestRecord> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl GoogleRequestExecutor for FakeExecutor {
        fn execute(
            &self,
            request: &GoogleRequest,
            timeout: Duration,
            output_limit: usize,
            cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<ProcessResult, GoogleRunnerError> {
            let built = GoogleRequestBuilder::build(request).map_err(GoogleRunnerError::Request)?;
            let url = Url::parse(&built.url).unwrap();
            let query = url
                .query_pairs()
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect();
            self.requests.lock().unwrap().push(RequestRecord {
                operation: request.operation(),
                path: url.path().to_owned(),
                query,
                timeout,
                output_limit,
                cancellation_forwarded: cancellation.is_some(),
            });

            let response = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("test supplied one result for every requested page");
            self.clock.advance(response.elapsed);
            if let Some(cancellation) = response.cancel_after {
                cancellation.store(true, Ordering::SeqCst);
            }
            response.result
        }
    }

    struct FakeCancellation(Arc<AtomicBool>);

    impl ReadCancellation for FakeCancellation {
        fn check(&self) -> Result<(), CancellationError> {
            if self.0.load(Ordering::SeqCst) {
                Err(CancellationError)
            } else {
                Ok(())
            }
        }

        fn wait_for_retry(&self, _duration: Duration) -> Result<(), CancellationError> {
            self.check()
        }
    }

    fn service_with(responses: Vec<PlannedResponse>) -> (Arc<FakeClock>, FakeExecutor) {
        let clock = Arc::new(FakeClock::default());
        let executor = FakeExecutor::new(clock.clone(), responses);
        (clock, executor)
    }

    fn date_range() -> CalendarDateRange {
        CalendarDateRange {
            start: instant("2026-03-08T08:00:00Z"),
            end_exclusive: instant("2026-03-08T18:00:00Z"),
            time_zone: "America/Los_Angeles".parse::<Tz>().unwrap(),
        }
    }

    fn instant(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn event(id: &str) -> Value {
        json!({
            "id": id,
            "summary": "Synthetic event",
            "start": {"dateTime": "2026-03-08T09:00:00-08:00"},
            "end": {"dateTime": "2026-03-08T10:00:00-08:00"}
        })
    }

    fn calendar(id: &str, title: &str, access_role: &str) -> Value {
        json!({"id": id, "summary": title, "accessRole": access_role})
    }

    #[test]
    fn calendar_and_task_lists_follow_swift_page_sizes_and_collect_all_pages() {
        let (clock, executor) = service_with(vec![
            PlannedResponse::json(json!({
                "items": [{"id":"cal-1","summary":"First","accessRole":"writer"}],
                "nextPageToken":"calendar-next"
            })),
            PlannedResponse::json(json!({
                "items": [{"id":"cal-2","summary":"Second","accessRole":"reader"}]
            })),
            PlannedResponse::json(json!({
                "items": [{"id":"list-1","title":"First"}],
                "nextPageToken":"list-next"
            })),
            PlannedResponse::json(json!({
                "items": [{"id":"list-2","title":"Second"}]
            })),
        ]);
        let service = GoogleReadService::new(&executor, clock.as_ref());

        let calendars = service.calendars(None).unwrap();
        let lists = service.task_lists(None).unwrap();

        assert_eq!(
            calendars
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["cal-1", "cal-2"]
        );
        assert_eq!(
            lists
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["list-1", "list-2"]
        );
        let requests = executor.records();
        assert_eq!(requests[0].operation, GoogleOperation::CalendarList);
        assert_eq!(
            requests[0].query,
            BTreeMap::from([("maxResults".into(), "250".into())])
        );
        assert_eq!(
            requests[1].query,
            BTreeMap::from([
                ("maxResults".into(), "250".into()),
                ("pageToken".into(), "calendar-next".into()),
            ])
        );
        assert_eq!(requests[2].operation, GoogleOperation::TaskListsList);
        assert_eq!(
            requests[2].query,
            BTreeMap::from([("maxResults".into(), "100".into())])
        );
        assert_eq!(
            requests[3].query,
            BTreeMap::from([
                ("maxResults".into(), "100".into()),
                ("pageToken".into(), "list-next".into()),
            ])
        );
        assert!(
            requests
                .iter()
                .all(|request| request.output_limit == RESPONSE_LIMIT)
        );
    }

    #[test]
    fn calendars_put_writable_entries_first_and_break_equal_titles_by_id() {
        let response = json!({
            "items": [
                calendar("reader-a", "Same", "reader"),
                calendar("writer-z", "Same", "writer"),
                calendar("owner-z", "Same", "owner"),
                calendar("writer-a", "Same", "writer")
            ]
        });
        let (clock, executor) = service_with(vec![PlannedResponse::json(response)]);
        let service = GoogleReadService::new(&executor, clock.as_ref());

        let calendars = service.calendars(None).unwrap();

        assert_eq!(
            calendars
                .iter()
                .map(|calendar| calendar.id.as_str())
                .collect::<Vec<_>>(),
            ["owner-z", "writer-a", "writer-z", "reader-a"]
        );
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn calendar_titles_follow_foundation_localized_standard_comparison() {
        use objc2_foundation::{NSComparisonResult, NSString};
        use std::cmp::Ordering;

        let titles = [
            ("cal-zulu", "Zulu"),
            ("cal-angstrom", "Ångström"),
            ("cal-eclair", "Éclair"),
            ("cal-eclair-plain", "eclair"),
            ("cal-yel", "Ель"),
            ("cal-yolka", "Ёлка"),
            ("cal-task-10", "Task 10"),
            ("cal-task-2", "Task 2"),
            ("cal-emoji", "План 🗓️"),
        ];
        let items: Vec<_> = titles
            .iter()
            .map(|(id, title)| calendar(id, title, "writer"))
            .collect();
        let response = json!({"items": items});
        let (clock, executor) = service_with(vec![PlannedResponse::json(response)]);
        let service = GoogleReadService::new(&executor, clock.as_ref());
        let mut expected: Vec<_> = titles
            .iter()
            .map(|(id, title)| CalendarInfo::decode_api(&calendar(id, title, "writer")).unwrap())
            .collect();
        expected.sort_by(|left, right| {
            let left_title = NSString::from_str(&left.title);
            let right_title = NSString::from_str(&right.title);
            let title_order = match left_title.localizedStandardCompare(&right_title) {
                NSComparisonResult::Ascending => Ordering::Less,
                NSComparisonResult::Same => Ordering::Equal,
                NSComparisonResult::Descending => Ordering::Greater,
            };
            title_order.then_with(|| left.id.cmp(&right.id))
        });

        let calendars = service.calendars(None).unwrap();

        assert_eq!(
            calendars
                .iter()
                .map(|calendar| calendar.id.as_str())
                .collect::<Vec<_>>(),
            expected
                .iter()
                .map(|calendar| calendar.id.as_str())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn events_send_exact_range_expansion_and_ordering_parameters_on_each_page() {
        let (clock, executor) = service_with(vec![
            PlannedResponse::json(
                json!({"items":[event("event-1")],"nextPageToken":"events-next"}),
            ),
            PlannedResponse::json(json!({"items":[event("event-2")]})),
        ]);
        let service = GoogleReadService::new(&executor, clock.as_ref());

        let events = service.events("cal/private", &date_range(), None).unwrap();

        assert_eq!(
            events
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["event-1", "event-2"]
        );
        let requests = executor.records();
        let expected = BTreeMap::from([
            ("timeMin".into(), "2026-03-08T08:00:00.000Z".into()),
            ("timeMax".into(), "2026-03-08T18:00:00.000Z".into()),
            ("timeZone".into(), "America/Los_Angeles".into()),
            ("singleEvents".into(), "true".into()),
            ("orderBy".into(), "startTime".into()),
            ("maxResults".into(), "250".into()),
        ]);
        assert_eq!(requests[0].operation, GoogleOperation::EventsList);
        assert!(requests[0].path.ends_with("/cal%2Fprivate/events"));
        assert_eq!(requests[0].query, expected);
        let mut second_expected = expected;
        second_expected.insert("pageToken".into(), "events-next".into());
        assert_eq!(requests[1].query, second_expected);
    }

    #[test]
    fn tasks_include_completed_hidden_and_page_through_with_swift_limits() {
        let (clock, executor) = service_with(vec![
            PlannedResponse::json(
                json!({"items":[{"id":"task-1","title":"First"}],"nextPageToken":"tasks-next"}),
            ),
            PlannedResponse::json(json!({"items":[{"id":"task-2","title":"Second"}]})),
        ]);
        let service = GoogleReadService::new(&executor, clock.as_ref());

        let tasks = service.tasks("list/id", None).unwrap();

        assert_eq!(
            tasks
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["task-1", "task-2"]
        );
        let requests = executor.records();
        let expected = BTreeMap::from([
            ("showCompleted".into(), "true".into()),
            ("showHidden".into(), "true".into()),
            ("showDeleted".into(), "false".into()),
            ("maxResults".into(), "100".into()),
        ]);
        assert_eq!(requests[0].operation, GoogleOperation::TasksList);
        assert!(requests[0].path.ends_with("/list%2Fid/tasks"));
        assert_eq!(requests[0].query, expected);
        let mut second_expected = expected;
        second_expected.insert("pageToken".into(), "tasks-next".into());
        assert_eq!(requests[1].query, second_expected);
    }

    #[test]
    fn event_and_task_identity_include_their_parent_resource() {
        let (clock, executor) = service_with(vec![
            PlannedResponse::json(json!({"items":[event("same-id")]})),
            PlannedResponse::json(json!({"items":[event("same-id")]})),
            PlannedResponse::json(json!({"items":[{"id":"same-id","title":"Task"}]})),
            PlannedResponse::json(json!({"items":[{"id":"same-id","title":"Task"}]})),
        ]);
        let service = GoogleReadService::new(&executor, clock.as_ref());
        let range = date_range();

        let event_a = service
            .events("calendar-a", &range, None)
            .unwrap()
            .remove(0);
        let event_b = service
            .events("calendar-b", &range, None)
            .unwrap()
            .remove(0);
        let task_a = service.tasks("list-a", None).unwrap().remove(0);
        let task_b = service.tasks("list-b", None).unwrap().remove(0);

        assert_eq!(
            event_a.identity(),
            CalendarEventIdentity {
                calendar_id: "calendar-a".into(),
                event_id: "same-id".into()
            }
        );
        assert_eq!(
            event_b.identity(),
            CalendarEventIdentity {
                calendar_id: "calendar-b".into(),
                event_id: "same-id".into()
            }
        );
        assert_eq!(
            task_a.selection_identity(),
            TaskSelectionIdentity {
                task_list_id: "list-a".into(),
                task_id: "same-id".into()
            }
        );
        assert_eq!(
            task_b.selection_identity(),
            TaskSelectionIdentity {
                task_list_id: "list-b".into(),
                task_id: "same-id".into()
            }
        );
        assert_ne!(event_a.identity(), event_b.identity());
        assert_ne!(task_a.selection_identity(), task_b.selection_identity());
    }

    #[test]
    fn malformed_later_page_does_not_publish_prior_page_items() {
        let (clock, executor) = service_with(vec![
            PlannedResponse::json(json!({
                "items": [{"id":"cal-1","summary":"First","accessRole":"writer"}],
                "nextPageToken":"next"
            })),
            PlannedResponse::json(json!({"items": {"malformed": true}})),
        ]);
        let service = GoogleReadService::new(&executor, clock.as_ref());

        let error = service.calendars(None).unwrap_err();

        assert!(matches!(error, GoogleReadError::Pagination(_)));
        assert!(!error.to_string().contains("cal-1"));
        assert_eq!(executor.records().len(), 2);
    }

    #[test]
    fn malformed_typed_item_and_unsafe_api_errors_are_sanitized() {
        let (clock, executor) = service_with(vec![
            PlannedResponse::json(json!({"items":[{"id":"missing-fields"}]})),
            PlannedResponse::failed(br#"{"error":{"code":403,"message":"private calendar body"}}"#),
        ]);
        let service = GoogleReadService::new(&executor, clock.as_ref());

        let malformed = service.calendars(None).unwrap_err();
        assert!(matches!(malformed, GoogleReadError::InvalidResponse(_)));
        assert!(!malformed.to_string().contains("missing-fields"));
        let api_error = service.calendars(None).unwrap_err();
        assert_eq!(api_error, GoogleReadError::ApiStatus(403));
        assert!(!api_error.to_string().contains("private calendar body"));
    }

    #[test]
    fn invalid_range_and_empty_resource_id_fail_before_execution() {
        let (clock, executor) = service_with(Vec::new());
        let service = GoogleReadService::new(&executor, clock.as_ref());
        let mut invalid_range = date_range();
        invalid_range.end_exclusive = invalid_range.start;

        assert_eq!(
            service.events("calendar", &invalid_range, None),
            Err(GoogleReadError::InvalidInput("date_range"))
        );
        assert!(matches!(
            service.tasks("", None),
            Err(GoogleReadError::Runner(GoogleRunnerError::Request(_)))
        ));
        assert!(executor.records().is_empty());
    }

    #[test]
    fn response_cap_is_enforced_even_for_a_fake_executor() {
        let (clock, executor) = service_with(vec![PlannedResponse {
            result: Ok(ProcessResult {
                exit_code: 0,
                stdout: vec![b'x'; RESPONSE_LIMIT + 1],
                stderr: Vec::new(),
            }),
            elapsed: Duration::ZERO,
            cancel_after: None,
        }]);
        let service = GoogleReadService::new(&executor, clock.as_ref());

        assert_eq!(
            service.calendars(None),
            Err(GoogleReadError::ResponseTooLarge)
        );
        assert_eq!(executor.records()[0].output_limit, RESPONSE_LIMIT);
    }

    #[test]
    fn one_collection_deadline_shrinks_the_next_page_timeout() {
        let (clock, executor) = service_with(vec![
            PlannedResponse::json(json!({
                "items": [{"id":"cal-1","summary":"First","accessRole":"writer"}],
                "nextPageToken":"next"
            }))
            .with_elapsed(COLLECTION_TIMEOUT - Duration::from_secs(1)),
            PlannedResponse::json(json!({
                "items": [{"id":"cal-2","summary":"Second","accessRole":"reader"}]
            })),
        ]);
        let service = GoogleReadService::new(&executor, clock.as_ref());

        assert_eq!(service.calendars(None).unwrap().len(), 2);
        let requests = executor.records();
        assert_eq!(requests[0].timeout, REQUEST_TIMEOUT);
        assert_eq!(requests[1].timeout, Duration::from_secs(1));
    }

    #[test]
    fn collection_deadline_expiry_stops_pagination_and_cancellation_is_forwarded() {
        let cancel_state = Arc::new(AtomicBool::new(false));
        let (clock, executor) = service_with(vec![
            PlannedResponse::json(json!({
                "items": [{"id":"cal-1","summary":"First","accessRole":"writer"}],
                "nextPageToken":"next"
            }))
            .with_elapsed(COLLECTION_TIMEOUT),
        ]);
        let service = GoogleReadService::new(&executor, clock.as_ref());
        let cancellation = FakeCancellation(cancel_state);

        assert_eq!(
            service.calendars(Some(&cancellation)),
            Err(GoogleReadError::DeadlineExceeded)
        );
        assert_eq!(executor.records().len(), 1);
        assert!(executor.records()[0].cancellation_forwarded);
    }

    #[test]
    fn cancellation_between_pages_prevents_publishing_or_requesting_more() {
        let state = Arc::new(AtomicBool::new(false));
        let (clock, executor) = service_with(vec![
            PlannedResponse::json(json!({
                "items": [{"id":"cal-1","summary":"First","accessRole":"writer"}],
                "nextPageToken":"next"
            }))
            .cancel_after(state.clone()),
        ]);
        let service = GoogleReadService::new(&executor, clock.as_ref());
        let cancellation = FakeCancellation(state);

        assert_eq!(
            service.calendars(Some(&cancellation)),
            Err(GoogleReadError::Cancelled)
        );
        assert_eq!(executor.records().len(), 1);
        assert!(executor.records()[0].cancellation_forwarded);
    }

    #[test]
    fn page_limit_is_enforced_without_requesting_page_one_thousand_and_one() {
        let responses = (0..MAX_PAGES)
            .map(|page| {
                PlannedResponse::json(json!({
                    "items": [],
                    "nextPageToken": format!("page-{page}")
                }))
            })
            .collect();
        let (clock, executor) = service_with(responses);
        let service = GoogleReadService::new(&executor, clock.as_ref());

        assert!(matches!(
            service.calendars(None),
            Err(GoogleReadError::Pagination(_))
        ));
        assert_eq!(executor.records().len(), MAX_PAGES);
    }
}
