//! Fakeable Google REST execution policy.
//!
//! This module owns retry, refresh, deadline, cancellation, and response
//! sanitization rules. The macOS HTTP adapter and credential store implement
//! the narrow interfaces below; this policy module performs no network or
//! Keychain I/O itself.

use crate::google_request::{
    BuiltGoogleRequest, GoogleOperation, GoogleRequest, GoogleRequestBuilder, GoogleRequestError,
    HttpMethod,
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_READ_ATTEMPTS: usize = 3;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(10);
const MAX_JITTER: Duration = Duration::from_millis(250);

/// A request ready for a platform HTTP adapter.
///
/// The URL comes from [`GoogleRequestBuilder`]; callers cannot supply an
/// arbitrary host through this type. Debug output deliberately omits header
/// values and request bodies because either may contain private data.
pub struct GoogleHttpRequest {
    /// Present only for validated Google API operations; OAuth endpoints have
    /// no product operation; their failures use a dedicated safe diagnostic.
    pub operation: Option<GoogleOperation>,
    pub method: HttpMethod,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

impl fmt::Debug for GoogleHttpRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleHttpRequest")
            .field("operation", &self.operation)
            .field("method", &self.method)
            // Paths and query values contain private calendar/task identities.
            .field("url", &"[REDACTED]")
            .field("header_names", &self.headers.keys().collect::<Vec<_>>())
            .field("body_bytes", &self.body.as_ref().map(Vec::len))
            .field("timeout", &self.timeout)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct GoogleHttpResponse {
    pub status_code: u16,
    /// Header names should be lowercase. The runner nevertheless performs a
    /// case-insensitive lookup for test adapters and platform differences.
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl fmt::Debug for GoogleHttpResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleHttpResponse")
            .field("status_code", &self.status_code)
            .field("header_names", &self.headers.keys().collect::<Vec<_>>())
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpFailure {
    Network,
    Redirected,
    TimedOut,
    OutputTooLarge,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenFailure {
    SetupRequired,
    Authentication,
    TimedOut,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CancellationError;

/// A Google API transport. It must stream and enforce `output_limit` before
/// retaining the full body. Implementations must reject redirects.
pub trait GoogleHttpClient: Send + Sync {
    fn send(
        &self,
        request: &GoogleHttpRequest,
        output_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<GoogleHttpResponse, HttpFailure>;

    /// Opt-in, typed OAuth diagnostics. Ordinary transports ignore this hook.
    fn record_oauth_failure(&self, _failure: crate::diagnostics::OAuthDiagnosticFailure) {}
}

/// A provider bound to one Google account/profile.
pub trait GoogleAccessTokenProvider: Send + Sync {
    fn access_token(&self, force_refresh: bool, deadline: Instant) -> Result<String, TokenFailure>;
}

/// Cancellation is intentionally exposed to reads and retry waits only.
/// `register`/`unregister` let a URLSession adapter connect cancellation to an
/// in-flight task; write requests are always passed `None` after submission
/// may begin.
pub trait ReadCancellation: Send + Sync {
    fn check(&self) -> Result<(), CancellationError>;

    /// Return `Err` when cancellation interrupts the wait.
    fn wait_for_retry(&self, duration: Duration) -> Result<(), CancellationError>;

    fn register(&self, _callback: Arc<dyn Fn() + Send + Sync>) -> Option<u64> {
        None
    }

    fn unregister(&self, _registration: u64) {}
}

pub trait RunnerClock: Send + Sync {
    fn monotonic_now(&self) -> Instant;
    fn wall_now(&self) -> SystemTime;
    fn sleep(&self, duration: Duration);
}

pub trait RetryJitter: Send + Sync {
    /// Return a nonnegative jitter. The runner caps this at 250 ms.
    fn sample(&self) -> Duration;
}

pub struct SystemRunnerClock;

impl RunnerClock for SystemRunnerClock {
    fn monotonic_now(&self) -> Instant {
        Instant::now()
    }

    fn wall_now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// Small non-cryptographic jitter source. Retry jitter is timing-only and is
/// not used for secrets or authorization decisions.
pub struct SystemRetryJitter;

impl RetryJitter for SystemRetryJitter {
    fn sample(&self) -> Duration {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let tick = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos() as u64;
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        Duration::from_micros(tick.wrapping_add(sequence.wrapping_mul(73)) % 250_001)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ProcessResult {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl fmt::Debug for ProcessResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProcessResult")
            .field("exit_code", &self.exit_code)
            .field("stdout_bytes", &self.stdout.len())
            .field("stderr_bytes", &self.stderr.len())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnsubmittedReason {
    Cancelled,
    DeadlineExceeded,
    ExecutorUnavailable,
    Token(TokenFailure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnknownOutcomeReason {
    Transport(HttpFailure),
    DeadlineExceeded,
    ResponseTooLarge,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoogleRunnerError {
    InvalidInvocation,
    Request(GoogleRequestError),
    Token(TokenFailure),
    Http(HttpFailure),
    ReadCancelled,
    DeadlineExceeded,
    ResponseTooLarge,
    MutationUnsubmitted(UnsubmittedReason),
    MutationOutcomeUnknown(UnknownOutcomeReason),
}

impl fmt::Display for GoogleRunnerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidInvocation => "Google request timeout or response limit is invalid",
            Self::Request(_) => "Google request is not allowed",
            Self::Token(TokenFailure::SetupRequired) => "Google account setup is required",
            Self::Token(TokenFailure::Authentication) => "Google authentication failed",
            Self::Token(TokenFailure::TimedOut) => "Google token request timed out",
            Self::Token(TokenFailure::Cancelled) => "Google token request was cancelled",
            Self::Http(HttpFailure::Network) => "Google network request failed",
            Self::Http(HttpFailure::Redirected) => "Google redirected the request",
            Self::Http(HttpFailure::TimedOut) => "Google network request timed out",
            Self::Http(HttpFailure::OutputTooLarge) => "Google response exceeded the size limit",
            Self::Http(HttpFailure::Cancelled) => "Google read was cancelled",
            Self::ReadCancelled => "Google read was cancelled",
            Self::DeadlineExceeded => "Google request deadline expired",
            Self::ResponseTooLarge => "Google response exceeded the size limit",
            Self::MutationUnsubmitted(_) => "Google mutation was not submitted",
            Self::MutationOutcomeUnknown(_) => {
                "Google mutation outcome is unknown and requires read-back"
            }
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for GoogleRunnerError {}

impl From<GoogleRequestError> for GoogleRunnerError {
    fn from(value: GoogleRequestError) -> Self {
        Self::Request(value)
    }
}

pub struct GoogleRESTRunner<'a> {
    http: &'a dyn GoogleHttpClient,
    tokens: &'a dyn GoogleAccessTokenProvider,
    clock: &'a dyn RunnerClock,
    jitter: &'a dyn RetryJitter,
}

impl<'a> GoogleRESTRunner<'a> {
    pub fn new(
        http: &'a dyn GoogleHttpClient,
        tokens: &'a dyn GoogleAccessTokenProvider,
        clock: &'a dyn RunnerClock,
        jitter: &'a dyn RetryJitter,
    ) -> Self {
        Self {
            http,
            tokens,
            clock,
            jitter,
        }
    }

    pub fn run(
        &self,
        request: &GoogleRequest,
        timeout: Duration,
        output_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<ProcessResult, GoogleRunnerError> {
        if timeout.is_zero() || output_limit == 0 {
            return Err(GoogleRunnerError::InvalidInvocation);
        }

        let built = GoogleRequestBuilder::build(request)?;
        let is_read = built.method == HttpMethod::Get;
        let start = self.clock.monotonic_now();
        let Some(deadline) = start.checked_add(timeout) else {
            return Err(if is_read {
                GoogleRunnerError::DeadlineExceeded
            } else {
                GoogleRunnerError::MutationUnsubmitted(UnsubmittedReason::DeadlineExceeded)
            });
        };
        let max_attempts = if is_read { MAX_READ_ATTEMPTS } else { 1 };
        let mut refreshed_after_unauthorized = false;
        let mut force_refresh = false;

        for attempt in 0..max_attempts {
            if let Some(cancellation) = cancellation
                && cancellation.check().is_err()
            {
                return Err(cancelled_error(is_read));
            }

            if remaining_until(self.clock.monotonic_now(), deadline).is_none() {
                return Err(deadline_error(is_read));
            }

            let token = match self.tokens.access_token(force_refresh, deadline) {
                Err(TokenFailure::Cancelled) if is_read => {
                    return Err(GoogleRunnerError::ReadCancelled);
                }
                Ok(token) => token,
                Err(error) if is_read => return Err(GoogleRunnerError::Token(error)),
                Err(error) => {
                    return Err(GoogleRunnerError::MutationUnsubmitted(
                        UnsubmittedReason::Token(error),
                    ));
                }
            };
            force_refresh = false;

            let remaining = match remaining_until(self.clock.monotonic_now(), deadline) {
                Some(remaining) => remaining,
                None => return Err(deadline_error(is_read)),
            };
            // `remaining_until` above is also the single timeout passed into
            // the platform adapter for the network phase.
            let http_request =
                make_http_request(request.operation(), built.clone(), token, remaining);
            let response = match self.http.send(
                &http_request,
                output_limit,
                if is_read { cancellation } else { None },
            ) {
                Err(HttpFailure::Cancelled) if is_read => {
                    return Err(GoogleRunnerError::ReadCancelled);
                }
                Ok(response) => response,
                Err(error) if is_read => return Err(GoogleRunnerError::Http(error)),
                Err(error) => {
                    return Err(GoogleRunnerError::MutationOutcomeUnknown(
                        UnknownOutcomeReason::Transport(error),
                    ));
                }
            };

            if response.body.len() > output_limit {
                return Err(if is_read {
                    GoogleRunnerError::ResponseTooLarge
                } else {
                    GoogleRunnerError::MutationOutcomeUnknown(
                        UnknownOutcomeReason::ResponseTooLarge,
                    )
                });
            }

            if remaining_until(self.clock.monotonic_now(), deadline).is_none() {
                return Err(if is_read {
                    GoogleRunnerError::DeadlineExceeded
                } else {
                    GoogleRunnerError::MutationOutcomeUnknown(
                        UnknownOutcomeReason::DeadlineExceeded,
                    )
                });
            }

            if (200..300).contains(&response.status_code) {
                return Ok(ProcessResult {
                    exit_code: 0,
                    stdout: response.body,
                    stderr: Vec::new(),
                });
            }

            if is_read
                && response.status_code == 401
                && !refreshed_after_unauthorized
                && attempt + 1 < max_attempts
            {
                refreshed_after_unauthorized = true;
                force_refresh = true;
                continue;
            }

            if is_read && attempt + 1 < max_attempts && is_retryable(&response) {
                let retry_after = retry_after_delay(
                    header_value(&response.headers, "retry-after"),
                    self.clock.wall_now(),
                );
                let delay =
                    retry_after.unwrap_or_else(|| retry_backoff(attempt, self.jitter.sample()));
                let delay = delay.min(MAX_RETRY_DELAY);
                let remaining = match remaining_until(self.clock.monotonic_now(), deadline) {
                    Some(remaining) => remaining,
                    None => return Err(GoogleRunnerError::DeadlineExceeded),
                };
                if delay >= remaining {
                    return Err(GoogleRunnerError::DeadlineExceeded);
                }
                if let Some(cancellation) = cancellation {
                    cancellation
                        .wait_for_retry(delay)
                        .map_err(|_| GoogleRunnerError::ReadCancelled)?;
                } else {
                    self.clock.sleep(delay);
                }
                continue;
            }

            return Ok(sanitized_http_failure(response.status_code));
        }

        Err(GoogleRunnerError::Http(HttpFailure::Network))
    }
}

fn make_http_request(
    operation: GoogleOperation,
    built: BuiltGoogleRequest,
    token: String,
    timeout: Duration,
) -> GoogleHttpRequest {
    let mut headers = BTreeMap::new();
    headers.insert("authorization".to_owned(), format!("Bearer {token}"));
    if built.body.is_some() {
        headers.insert("content-type".to_owned(), "application/json".to_owned());
    }
    GoogleHttpRequest {
        operation: Some(operation),
        method: built.method,
        url: built.url,
        headers,
        body: built.body,
        timeout,
    }
}

fn remaining_until(now: Instant, deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(now)
        .filter(|remaining| !remaining.is_zero())
}

fn cancelled_error(is_read: bool) -> GoogleRunnerError {
    if is_read {
        GoogleRunnerError::ReadCancelled
    } else {
        GoogleRunnerError::MutationUnsubmitted(UnsubmittedReason::Cancelled)
    }
}

fn deadline_error(is_read: bool) -> GoogleRunnerError {
    if is_read {
        GoogleRunnerError::DeadlineExceeded
    } else {
        GoogleRunnerError::MutationUnsubmitted(UnsubmittedReason::DeadlineExceeded)
    }
}

fn is_retryable(response: &GoogleHttpResponse) -> bool {
    response.status_code == 429
        || (500..600).contains(&response.status_code)
        || (response.status_code == 403 && is_quota_error(&response.body))
}

fn is_quota_error(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let Some(errors) = value
        .get("error")
        .and_then(|error| error.get("errors"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    errors.iter().any(|entry| {
        matches!(
            entry.get("reason").and_then(Value::as_str),
            Some("rateLimitExceeded" | "userRateLimitExceeded" | "quotaExceeded")
        )
    })
}

fn retry_after_delay(value: Option<&str>, now: SystemTime) -> Option<Duration> {
    let value = value?.trim();
    if let Ok(seconds) = value.parse::<f64>()
        && seconds.is_finite()
        && seconds >= 0.0
    {
        return Some(Duration::from_secs_f64(
            seconds.min(MAX_RETRY_DELAY.as_secs_f64()),
        ));
    }

    let target = DateTime::parse_from_rfc2822(value)
        .ok()?
        .with_timezone(&Utc);
    let now_since_epoch = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let now_seconds = i64::try_from(now_since_epoch.as_secs()).unwrap_or(i64::MAX);
    let whole_seconds = target.timestamp().saturating_sub(now_seconds);
    if whole_seconds <= 0 {
        return Some(Duration::ZERO);
    }
    let delay = Duration::from_secs(whole_seconds as u64)
        .saturating_sub(Duration::from_nanos(now_since_epoch.subsec_nanos() as u64));
    Some(delay.min(MAX_RETRY_DELAY))
}

fn retry_backoff(attempt: usize, jitter: Duration) -> Duration {
    let multiplier = 1u32.checked_shl(attempt as u32).unwrap_or(u32::MAX);
    let base = Duration::from_millis(250).saturating_mul(multiplier);
    base.saturating_add(jitter.min(MAX_JITTER))
        .min(MAX_RETRY_DELAY)
}

fn header_value<'a>(headers: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn sanitized_http_failure(status_code: u16) -> ProcessResult {
    ProcessResult {
        exit_code: 1,
        stdout: Vec::new(),
        stderr: format!("{{\"error\":{{\"code\":{status_code}}}}}").into_bytes(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::google_request::{GoogleOperation, MutationAuthorization};
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FakeHttp {
        responses: Mutex<VecDeque<Result<GoogleHttpResponse, HttpFailure>>>,
        calls: Mutex<Vec<HttpCall>>,
    }

    #[derive(Clone)]
    struct HttpCall {
        method: HttpMethod,
        url: String,
        timeout: Duration,
        output_limit: usize,
        has_cancellation: bool,
    }

    impl FakeHttp {
        fn new(
            responses: impl IntoIterator<Item = Result<GoogleHttpResponse, HttpFailure>>,
        ) -> Self {
            Self {
                responses: Mutex::new(responses.into_iter().collect()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<HttpCall> {
            self.calls.lock().expect("HTTP calls lock").clone()
        }
    }

    impl GoogleHttpClient for FakeHttp {
        fn send(
            &self,
            request: &GoogleHttpRequest,
            output_limit: usize,
            cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<GoogleHttpResponse, HttpFailure> {
            if let Some(cancellation) = cancellation {
                cancellation.check().map_err(|_| HttpFailure::Cancelled)?;
            }
            self.calls.lock().expect("HTTP calls lock").push(HttpCall {
                method: request.method,
                url: request.url.clone(),
                timeout: request.timeout,
                output_limit,
                has_cancellation: cancellation.is_some(),
            });
            let mut responses = self.responses.lock().expect("HTTP responses lock");
            responses.pop_front().unwrap_or(Err(HttpFailure::Network))
        }
    }

    struct FakeTokens {
        outcomes: Mutex<VecDeque<Result<String, TokenFailure>>>,
        calls: Mutex<Vec<(bool, Instant)>>,
        clock: Option<Arc<FakeClock>>,
        advance_before_return: Duration,
    }

    impl FakeTokens {
        fn returning_tokens() -> Self {
            Self {
                outcomes: Mutex::new(VecDeque::new()),
                calls: Mutex::new(Vec::new()),
                clock: None,
                advance_before_return: Duration::ZERO,
            }
        }

        fn calls(&self) -> Vec<(bool, Instant)> {
            self.calls.lock().expect("token calls lock").clone()
        }
    }

    impl GoogleAccessTokenProvider for FakeTokens {
        fn access_token(
            &self,
            force_refresh: bool,
            deadline: Instant,
        ) -> Result<String, TokenFailure> {
            self.calls
                .lock()
                .expect("token calls lock")
                .push((force_refresh, deadline));
            if let Some(clock) = &self.clock {
                clock.advance(self.advance_before_return);
            }
            self.outcomes
                .lock()
                .expect("token outcomes lock")
                .pop_front()
                .unwrap_or_else(|| Ok("synthetic-access-token".to_owned()))
        }
    }

    struct FakeClock {
        start: Instant,
        wall_start: SystemTime,
        elapsed: Mutex<Duration>,
        sleeps: Mutex<Vec<Duration>>,
    }

    impl FakeClock {
        fn new(wall_start: SystemTime) -> Self {
            Self {
                start: Instant::now(),
                wall_start,
                elapsed: Mutex::new(Duration::ZERO),
                sleeps: Mutex::new(Vec::new()),
            }
        }

        fn advance(&self, duration: Duration) {
            let mut elapsed = self.elapsed.lock().expect("clock lock");
            *elapsed = elapsed.saturating_add(duration);
        }

        fn sleeps(&self) -> Vec<Duration> {
            self.sleeps.lock().expect("sleep lock").clone()
        }
    }

    impl RunnerClock for FakeClock {
        fn monotonic_now(&self) -> Instant {
            self.start + *self.elapsed.lock().expect("clock lock")
        }

        fn wall_now(&self) -> SystemTime {
            self.wall_start + *self.elapsed.lock().expect("clock lock")
        }

        fn sleep(&self, duration: Duration) {
            self.sleeps.lock().expect("sleep lock").push(duration);
            self.advance(duration);
        }
    }

    struct FixedJitter(Duration);

    impl RetryJitter for FixedJitter {
        fn sample(&self) -> Duration {
            self.0
        }
    }

    struct FakeCancellation {
        cancelled: AtomicBool,
        cancel_on_wait: bool,
        waits: Mutex<Vec<Duration>>,
    }

    impl FakeCancellation {
        fn new(cancel_on_wait: bool) -> Self {
            Self {
                cancelled: AtomicBool::new(false),
                cancel_on_wait,
                waits: Mutex::new(Vec::new()),
            }
        }

        fn waits(&self) -> Vec<Duration> {
            self.waits.lock().expect("cancellation waits lock").clone()
        }
    }

    impl ReadCancellation for FakeCancellation {
        fn check(&self) -> Result<(), CancellationError> {
            if self.cancelled.load(Ordering::SeqCst) {
                Err(CancellationError)
            } else {
                Ok(())
            }
        }

        fn wait_for_retry(&self, duration: Duration) -> Result<(), CancellationError> {
            self.waits
                .lock()
                .expect("cancellation waits lock")
                .push(duration);
            if self.cancel_on_wait {
                self.cancelled.store(true, Ordering::SeqCst);
            }
            self.check()
        }
    }

    fn response(status_code: u16, body: impl Into<Vec<u8>>) -> GoogleHttpResponse {
        GoogleHttpResponse {
            status_code,
            headers: BTreeMap::new(),
            body: body.into(),
        }
    }

    fn authorized_request(operation: GoogleOperation) -> GoogleRequest {
        match operation {
            GoogleOperation::TaskInsert => GoogleRequest::authorized(
                operation,
                json!({"tasklist":"synthetic-list"}),
                Some(json!({"title":"Synthetic"})),
                MutationAuthorization::UserSave,
            ),
            GoogleOperation::TasksList => {
                GoogleRequest::new(operation, json!({"tasklist":"synthetic-list"}), None)
            }
            _ => GoogleRequest::new(operation, json!({}), None),
        }
    }

    fn runner<'a>(
        http: &'a FakeHttp,
        tokens: &'a FakeTokens,
        clock: &'a FakeClock,
        jitter: &'a FixedJitter,
    ) -> GoogleRESTRunner<'a> {
        GoogleRESTRunner::new(http, tokens, clock, jitter)
    }

    fn epoch() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_000_000_000)
    }

    #[test]
    fn read_401_forces_one_refresh_then_succeeds() {
        let http = FakeHttp::new([
            Ok(response(401, b"ignored".to_vec())),
            Ok(response(200, b"{}".to_vec())),
        ]);
        let tokens = FakeTokens::returning_tokens();
        let clock = FakeClock::new(epoch());
        let jitter = FixedJitter(Duration::ZERO);

        let result = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TasksList),
                Duration::from_secs(5),
                1024,
                None,
            )
            .expect("read succeeds after refresh");

        assert_eq!(result.exit_code, 0);
        assert_eq!(http.calls().len(), 2);
        assert!(
            http.calls()[0]
                .url
                .starts_with("https://tasks.googleapis.com/")
        );
        assert!(http.calls()[0].timeout <= Duration::from_secs(5));
        assert_eq!(
            tokens.calls().iter().map(|call| call.0).collect::<Vec<_>>(),
            [false, true]
        );
    }

    #[test]
    fn read_401_refresh_is_attempt_bounded_and_only_forced_once() {
        let http = FakeHttp::new([Ok(response(401, Vec::new())), Ok(response(401, Vec::new()))]);
        let tokens = FakeTokens::returning_tokens();
        let clock = FakeClock::new(epoch());
        let jitter = FixedJitter(Duration::ZERO);
        let result = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TasksList),
                Duration::from_secs(5),
                1024,
                None,
            )
            .expect("server rejection is returned as sanitized process failure");

        assert_eq!(http.calls().len(), 2);
        assert_eq!(
            tokens.calls().iter().map(|call| call.0).collect::<Vec<_>>(),
            [false, true]
        );
        assert_eq!(result.stderr, br#"{"error":{"code":401}}"#);
    }

    #[test]
    fn reads_retry_429_and_honor_numeric_retry_after() {
        let mut throttled = response(429, b"private server body".to_vec());
        throttled
            .headers
            .insert("Retry-After".to_owned(), "2".to_owned());
        let http = FakeHttp::new([Ok(throttled), Ok(response(200, b"[]".to_vec()))]);
        let tokens = FakeTokens::returning_tokens();
        let clock = FakeClock::new(epoch());
        let jitter = FixedJitter(Duration::from_millis(200));
        let result = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TasksList),
                Duration::from_secs(5),
                1024,
                None,
            )
            .expect("retry succeeds");

        assert_eq!(result.stdout, b"[]");
        assert_eq!(http.calls().len(), 2);
        assert_eq!(clock.sleeps(), [Duration::from_secs(2)]);
    }

    #[test]
    fn reads_retry_quota_403_but_do_not_retry_other_forbidden_responses() {
        let tokens = FakeTokens::returning_tokens();
        let jitter = FixedJitter(Duration::ZERO);
        for reason in [
            "rateLimitExceeded",
            "userRateLimitExceeded",
            "quotaExceeded",
        ] {
            let body = format!(r#"{{"error":{{"errors":[{{"reason":"{reason}"}}]}}}}"#);
            let http = FakeHttp::new([
                Ok(response(403, body.into_bytes())),
                Ok(response(200, b"[]".to_vec())),
            ]);
            let clock = FakeClock::new(epoch());
            let result = runner(&http, &tokens, &clock, &jitter)
                .run(
                    &authorized_request(GoogleOperation::TasksList),
                    Duration::from_secs(5),
                    1024,
                    None,
                )
                .expect("quota retry succeeds");
            assert_eq!(result.exit_code, 0);
            assert_eq!(clock.sleeps(), [Duration::from_millis(250)]);
        }

        let forbidden = FakeHttp::new([Ok(response(
            403,
            br#"{"error":{"message":"denied"}}"#.to_vec(),
        ))]);
        let forbidden_clock = FakeClock::new(epoch());
        let result = runner(&forbidden, &tokens, &forbidden_clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TasksList),
                Duration::from_secs(5),
                1024,
                None,
            )
            .expect("ordinary forbidden response is not a transport error");
        assert_eq!(forbidden.calls().len(), 1);
        assert_eq!(result.stderr, br#"{"error":{"code":403}}"#);
    }

    #[test]
    fn reads_retry_5xx_at_most_three_attempts_and_cap_backoff() {
        let http = FakeHttp::new([
            Ok(response(503, Vec::new())),
            Ok(response(500, Vec::new())),
            Ok(response(502, b"private".to_vec())),
        ]);
        let tokens = FakeTokens::returning_tokens();
        let clock = FakeClock::new(epoch());
        let jitter = FixedJitter(Duration::from_secs(20));
        let result = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TasksList),
                Duration::from_secs(30),
                1024,
                None,
            )
            .expect("final server error is sanitized");

        assert_eq!(http.calls().len(), 3);
        assert_eq!(
            clock.sleeps(),
            [Duration::from_millis(500), Duration::from_millis(750)]
        );
        assert_eq!(result.stderr, br#"{"error":{"code":502}}"#);
        assert!(
            !result
                .stderr
                .windows(b"private".len())
                .any(|window| window == b"private")
        );
    }

    #[test]
    fn writes_are_never_retried_and_http_failure_is_uncertain() {
        let http = FakeHttp::new([Err(HttpFailure::Network)]);
        let tokens = FakeTokens::returning_tokens();
        let clock = FakeClock::new(epoch());
        let jitter = FixedJitter(Duration::ZERO);
        let error = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TaskInsert),
                Duration::from_secs(5),
                1024,
                None,
            )
            .expect_err("post-send failure is uncertain");

        assert_eq!(http.calls().len(), 1);
        assert_eq!(http.calls()[0].method, HttpMethod::Post);
        assert!(!http.calls()[0].has_cancellation);
        assert!(matches!(
            error,
            GoogleRunnerError::MutationOutcomeUnknown(UnknownOutcomeReason::Transport(
                HttpFailure::Network
            ))
        ));

        let http = FakeHttp::new([Ok(response(503, b"private server body".to_vec()))]);
        let result = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TaskInsert),
                Duration::from_secs(5),
                1024,
                None,
            )
            .expect("HTTP status is returned to the durable recovery layer");
        assert_eq!(http.calls().len(), 1);
        assert_eq!(result.stderr, br#"{"error":{"code":503}}"#);
        assert!(
            !result
                .stderr
                .windows(b"private server body".len())
                .any(|window| window == b"private server body")
        );
    }

    #[test]
    fn token_failure_and_expiry_before_write_are_unsubmitted() {
        let http = FakeHttp::new([]);
        let clock = FakeClock::new(epoch());
        let jitter = FixedJitter(Duration::ZERO);
        let tokens = FakeTokens {
            outcomes: Mutex::new(VecDeque::from([Err(TokenFailure::Authentication)])),
            calls: Mutex::new(Vec::new()),
            clock: None,
            advance_before_return: Duration::ZERO,
        };
        let error = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TaskInsert),
                Duration::from_secs(5),
                1024,
                None,
            )
            .expect_err("token failure occurs before submission");
        assert_eq!(http.calls().len(), 0);
        assert_eq!(
            error,
            GoogleRunnerError::MutationUnsubmitted(UnsubmittedReason::Token(
                TokenFailure::Authentication
            ))
        );

        let expired_clock = Arc::new(FakeClock::new(epoch()));
        let expired_tokens = FakeTokens {
            outcomes: Mutex::new(VecDeque::new()),
            calls: Mutex::new(Vec::new()),
            clock: Some(expired_clock.clone()),
            advance_before_return: Duration::from_secs(6),
        };
        let http = FakeHttp::new([]);
        let error = GoogleRESTRunner::new(&http, &expired_tokens, expired_clock.as_ref(), &jitter)
            .run(
                &authorized_request(GoogleOperation::TaskInsert),
                Duration::from_secs(5),
                1024,
                None,
            )
            .expect_err("expired deadline occurs before submission");
        assert_eq!(http.calls().len(), 0);
        assert_eq!(
            error,
            GoogleRunnerError::MutationUnsubmitted(UnsubmittedReason::DeadlineExceeded)
        );
    }

    #[test]
    fn token_time_is_subtracted_from_the_shared_network_deadline() {
        let http = FakeHttp::new([Ok(response(200, b"[]".to_vec()))]);
        let clock = Arc::new(FakeClock::new(epoch()));
        let tokens = FakeTokens {
            outcomes: Mutex::new(VecDeque::new()),
            calls: Mutex::new(Vec::new()),
            clock: Some(clock.clone()),
            advance_before_return: Duration::from_secs(2),
        };
        let jitter = FixedJitter(Duration::ZERO);
        let result = GoogleRESTRunner::new(&http, &tokens, clock.as_ref(), &jitter)
            .run(
                &authorized_request(GoogleOperation::TasksList),
                Duration::from_secs(5),
                1024,
                None,
            )
            .expect("read succeeds within the remaining shared deadline");

        assert_eq!(result.exit_code, 0);
        assert_eq!(http.calls()[0].timeout, Duration::from_secs(3));
    }

    #[test]
    fn cancellation_is_forwarded_to_reads_and_interrupts_backoff() {
        let http = FakeHttp::new([
            Ok(response(429, Vec::new())),
            Ok(response(200, b"[]".to_vec())),
        ]);
        let tokens = FakeTokens::returning_tokens();
        let clock = FakeClock::new(epoch());
        let jitter = FixedJitter(Duration::ZERO);
        let cancellation = FakeCancellation::new(true);
        let error = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TasksList),
                Duration::from_secs(5),
                1024,
                Some(&cancellation),
            )
            .expect_err("cancellation interrupts retry wait");
        assert_eq!(error, GoogleRunnerError::ReadCancelled);
        assert_eq!(http.calls().len(), 1);
        assert!(http.calls()[0].has_cancellation);
        assert_eq!(cancellation.waits(), [Duration::from_millis(250)]);
    }

    #[test]
    fn cancellation_before_write_is_unsubmitted_but_not_forwarded_to_http() {
        let http = FakeHttp::new([Ok(response(200, b"{}".to_vec()))]);
        let tokens = FakeTokens::returning_tokens();
        let clock = FakeClock::new(epoch());
        let jitter = FixedJitter(Duration::ZERO);
        let cancellation = FakeCancellation::new(false);
        cancellation.cancelled.store(true, Ordering::SeqCst);
        let error = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TaskInsert),
                Duration::from_secs(5),
                1024,
                Some(&cancellation),
            )
            .expect_err("cancelled write has not been submitted");
        assert_eq!(
            error,
            GoogleRunnerError::MutationUnsubmitted(UnsubmittedReason::Cancelled)
        );
        assert!(http.calls().is_empty());

        let http = FakeHttp::new([Ok(response(200, b"{}".to_vec()))]);
        let result = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TaskInsert),
                Duration::from_secs(5),
                1024,
                None,
            )
            .expect("write can succeed without cancellation");
        assert_eq!(result.exit_code, 0);
        assert!(!http.calls()[0].has_cancellation);
    }

    #[test]
    fn date_retry_after_and_shared_deadline_are_enforced() {
        let target =
            DateTime::parse_from_rfc2822("Wed, 21 Oct 2015 07:28:00 GMT").expect("valid HTTP-date");
        let wall_start = UNIX_EPOCH + Duration::from_secs(target.timestamp() as u64 - 5);
        let mut retry_after = response(503, Vec::new());
        retry_after.headers.insert(
            "retry-after".to_owned(),
            "Wed, 21 Oct 2015 07:28:00 GMT".to_owned(),
        );
        let http = FakeHttp::new([Ok(retry_after), Ok(response(200, b"[]".to_vec()))]);
        let tokens = FakeTokens::returning_tokens();
        let clock = FakeClock::new(wall_start);
        let jitter = FixedJitter(Duration::ZERO);
        let result = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TasksList),
                Duration::from_secs(10),
                1024,
                None,
            )
            .expect("date Retry-After retry succeeds");
        assert_eq!(result.exit_code, 0);
        assert_eq!(clock.sleeps(), [Duration::from_secs(5)]);

        let mut throttled = response(429, Vec::new());
        throttled
            .headers
            .insert("retry-after".to_owned(), "1".to_owned());
        let http = FakeHttp::new([Ok(throttled), Ok(response(200, b"[]".to_vec()))]);
        let clock = FakeClock::new(epoch());
        let error = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TasksList),
                Duration::from_secs(1),
                1024,
                None,
            )
            .expect_err("backoff cannot overrun the shared deadline");
        assert_eq!(error, GoogleRunnerError::DeadlineExceeded);
        assert_eq!(http.calls().len(), 1);
        assert!(clock.sleeps().is_empty());
    }

    #[test]
    fn response_limit_and_non_success_body_are_handled_without_leaking_server_text() {
        let http = FakeHttp::new([Ok(response(200, b"12345".to_vec()))]);
        let tokens = FakeTokens::returning_tokens();
        let clock = FakeClock::new(epoch());
        let jitter = FixedJitter(Duration::ZERO);
        let error = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TasksList),
                Duration::from_secs(5),
                4,
                None,
            )
            .expect_err("oversized response is rejected");
        assert_eq!(error, GoogleRunnerError::ResponseTooLarge);
        assert_eq!(http.calls()[0].output_limit, 4);

        let secret_body = b"private title and token-like server details".to_vec();
        let http = FakeHttp::new([Ok(response(400, secret_body.clone()))]);
        let result = runner(&http, &tokens, &clock, &jitter)
            .run(
                &authorized_request(GoogleOperation::TasksList),
                Duration::from_secs(5),
                1024,
                None,
            )
            .expect("HTTP error becomes sanitized process result");
        assert_eq!(result.exit_code, 1);
        assert_eq!(result.stdout, Vec::<u8>::new());
        assert_eq!(result.stderr, br#"{"error":{"code":400}}"#);
        assert!(
            !result
                .stderr
                .windows(secret_body.len())
                .any(|window| window == secret_body)
        );
    }

    #[test]
    fn request_debug_output_redacts_authorization_and_body() {
        let built = GoogleRequestBuilder::build(&GoogleRequest::authorized(
            GoogleOperation::TaskInsert,
            json!({"tasklist":"synthetic-list"}),
            Some(json!({"title":"private title"})),
            MutationAuthorization::UserSave,
        ))
        .expect("valid request");
        let request = make_http_request(
            GoogleOperation::CalendarList,
            built,
            "synthetic-secret".to_owned(),
            Duration::from_secs(1),
        );
        let debug = format!("{request:?}");
        assert!(!debug.contains("synthetic-secret"));
        assert!(!debug.contains("private title"));
        assert!(!debug.contains("synthetic-list"));
        assert!(debug.contains("authorization"));

        let result = ProcessResult {
            exit_code: 1,
            stdout: b"private response title".to_vec(),
            stderr: b"private response error".to_vec(),
        };
        let debug = format!("{result:?}");
        assert!(!debug.contains("private response title"));
        assert!(!debug.contains("private response error"));
    }
}
