//! Bounded macOS HTTP transport backed by Foundation `NSURLSession`.
//!
//! This is the only module that contains Objective-C protocol callbacks for
//! Google HTTP traffic. Redirects are rejected before URLSession can submit a
//! second request, which prevents credentials from crossing origins.

#![deny(unsafe_op_in_unsafe_fn)]

use crate::google_request::HttpMethod;
use crate::google_runner::{
    GoogleHttpClient, GoogleHttpRequest, GoogleHttpResponse, HttpFailure, ReadCancellation,
};
use block2::DynBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{
    NSData, NSError, NSHTTPURLResponse, NSObject, NSObjectProtocol, NSOperationQueue, NSString,
    NSURL, NSURLCache, NSURLRequestCachePolicy, NSURLSession, NSURLSessionConfiguration,
    NSURLSessionDataDelegate, NSURLSessionDataTask, NSURLSessionDelegate,
    NSURLSessionResponseDisposition as ResponseDisposition, NSURLSessionTask,
    NSURLSessionTaskDelegate,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use url::Url;

const MAX_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const CANCELLATION_POLL_INTERVAL: Duration = Duration::from_millis(50);
const MAX_AUTHORIZATION_HEADER_BYTES: usize = 8192;
const MAX_RETRY_AFTER_HEADER_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Endpoint {
    GoogleApi,
    OAuthToken,
    UserInfo,
    Avatar,
}

#[derive(Default)]
struct FlightResult {
    status_code: Option<u16>,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
    failure: Option<HttpFailure>,
    complete: bool,
}

struct Flight {
    output_limit: usize,
    result: Mutex<FlightResult>,
    changed: Condvar,
}

impl Flight {
    fn new(output_limit: usize) -> Self {
        Self {
            output_limit,
            result: Mutex::new(FlightResult::default()),
            changed: Condvar::new(),
        }
    }

    fn set_failure(&self, failure: HttpFailure) {
        let mut result = lock_unpoisoned(&self.result);
        if !result.complete && result.failure.is_none() {
            result.failure = Some(failure);
        }
        self.changed.notify_all();
    }

    fn failure(&self) -> Option<HttpFailure> {
        lock_unpoisoned(&self.result).failure
    }

    fn wait(
        &self,
        timeout: Duration,
        cancellation: Option<&dyn ReadCancellation>,
        callback_registered: bool,
    ) -> Result<GoogleHttpResponse, HttpFailure> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(Instant::now);
        let mut result = lock_unpoisoned(&self.result);

        loop {
            if let Some(failure) = result.failure {
                return Err(failure);
            }
            if result.complete {
                return match result.status_code {
                    Some(status_code) => Ok(GoogleHttpResponse {
                        status_code,
                        headers: std::mem::take(&mut result.headers),
                        body: std::mem::take(&mut result.body),
                    }),
                    None => Err(HttpFailure::Network),
                };
            }

            let now = Instant::now();
            let Some(remaining) = deadline.checked_duration_since(now) else {
                if result.failure.is_none() {
                    result.failure = Some(HttpFailure::TimedOut);
                }
                self.changed.notify_all();
                return Err(result.failure.unwrap_or(HttpFailure::TimedOut));
            };
            if remaining.is_zero() {
                if result.failure.is_none() {
                    result.failure = Some(HttpFailure::TimedOut);
                }
                self.changed.notify_all();
                return Err(result.failure.unwrap_or(HttpFailure::TimedOut));
            }

            let wait_for = if cancellation.is_some() && !callback_registered {
                remaining.min(CANCELLATION_POLL_INTERVAL)
            } else {
                remaining
            };
            let (next_result, wait_state) = self
                .changed
                .wait_timeout(result, wait_for)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            result = next_result;

            if cancellation.is_some()
                && !callback_registered
                && wait_state.timed_out()
                && !result.complete
                && result.failure.is_none()
            {
                drop(result);
                let was_cancelled = cancellation.is_some_and(|token| token.check().is_err());
                result = lock_unpoisoned(&self.result);
                if was_cancelled && !result.complete && result.failure.is_none() {
                    result.failure = Some(HttpFailure::Cancelled);
                    self.changed.notify_all();
                }
            }
        }
    }
}

#[derive(Default)]
struct SessionState {
    flights: Mutex<HashMap<usize, Arc<Flight>>>,
}

impl SessionState {
    fn insert(&self, task_id: usize, flight: Arc<Flight>) {
        lock_unpoisoned(&self.flights).insert(task_id, flight);
    }

    fn remove(&self, task_id: usize) {
        lock_unpoisoned(&self.flights).remove(&task_id);
    }

    fn get(&self, task_id: usize) -> Option<Arc<Flight>> {
        lock_unpoisoned(&self.flights).get(&task_id).cloned()
    }
}

#[derive(Clone)]
struct SessionDelegateIvars {
    shared: Arc<SessionState>,
}

define_class!(
    // SAFETY:
    // - NSObject has no subclassing requirements that this class violates.
    // - The class has no custom Drop implementation; objc2 releases its ivars.
    #[unsafe(super(NSObject))]
    #[ivars = SessionDelegateIvars]
    struct URLSessionDelegateAdapter;

    // SAFETY: NSObjectProtocol has no additional safety requirements.
    unsafe impl NSObjectProtocol for URLSessionDelegateAdapter {}

    // SAFETY: The protocol requires Send + Sync; those guarantees are provided
    // by the delegate's synchronized ivars above.
    unsafe impl NSURLSessionDelegate for URLSessionDelegateAdapter {}

    // SAFETY: The callback signatures match the NSURLSessionTaskDelegate
    // protocol, and shared state is synchronized by SessionState/Flight.
    #[allow(non_snake_case)]
    unsafe impl NSURLSessionTaskDelegate for URLSessionDelegateAdapter {
        #[unsafe(method(URLSession:task:willPerformHTTPRedirection:newRequest:completionHandler:))]
        unsafe fn URLSession_task_willPerformHTTPRedirection_newRequest_completionHandler(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionTask,
            _response: &NSHTTPURLResponse,
            _request: &objc2_foundation::NSURLRequest,
            completion_handler: &DynBlock<dyn Fn(*mut objc2_foundation::NSURLRequest)>,
        ) {
            if let Some(flight) = self.ivars().shared.get(task.taskIdentifier()) {
                flight.set_failure(HttpFailure::Redirected);
            }
            // SAFETY: NSURLSession supplies this sendable completion block for
            // the callback, and its contract requires calling it exactly once.
            completion_handler.call((std::ptr::null_mut(),));
        }

        #[unsafe(method(URLSession:task:didCompleteWithError:))]
        fn URLSession_task_didCompleteWithError(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionTask,
            error: Option<&NSError>,
        ) {
            if let Some(flight) = self.ivars().shared.get(task.taskIdentifier()) {
                let mut result = lock_unpoisoned(&flight.result);
                if !result.complete
                    && result.failure.is_none()
                    && let Some(error) = error
                {
                    result.failure =
                        Some(if error.code() == objc2_foundation::NSURLErrorTimedOut {
                            HttpFailure::TimedOut
                        } else {
                            HttpFailure::Network
                        });
                }
                result.complete = true;
                flight.changed.notify_all();
            }
        }
    }

    // SAFETY: The callback signatures match NSURLSessionDataDelegate. Its
    // inherited task/session delegate protocol implementations are present.
    #[allow(non_snake_case)]
    unsafe impl NSURLSessionDataDelegate for URLSessionDelegateAdapter {
        #[unsafe(method(URLSession:dataTask:didReceiveResponse:completionHandler:))]
        unsafe fn URLSession_dataTask_didReceiveResponse_completionHandler(
            &self,
            _session: &NSURLSession,
            data_task: &NSURLSessionDataTask,
            response: &objc2_foundation::NSURLResponse,
            completion_handler: &DynBlock<dyn Fn(ResponseDisposition)>,
        ) {
            let disposition = match self.ivars().shared.get(data_task.taskIdentifier()) {
                Some(flight) => receive_response(&flight, response),
                None => ResponseDisposition::Cancel,
            };
            // SAFETY: NSURLSession supplies this sendable completion block for
            // the callback, and its contract requires calling it exactly once.
            completion_handler.call((disposition,));
        }

        #[unsafe(method(URLSession:dataTask:didReceiveData:))]
        fn URLSession_dataTask_didReceiveData(
            &self,
            _session: &NSURLSession,
            data_task: &NSURLSessionDataTask,
            data: &NSData,
        ) {
            if let Some(flight) = self.ivars().shared.get(data_task.taskIdentifier()) {
                receive_data(&flight, data_task, data);
            }
        }
    }
);

// SAFETY: The only ivar is a thread-safe Arc; every shared flight is protected
// by a Mutex, and URLSession invokes callbacks on its delegate queue. The
// Objective-C object has no thread-affine Foundation state.
unsafe impl Send for URLSessionDelegateAdapter {}
// SAFETY: The same synchronization and thread-affinity guarantees as Send
// apply to shared references to the delegate.
unsafe impl Sync for URLSessionDelegateAdapter {}

impl URLSessionDelegateAdapter {
    fn new(shared: Arc<SessionState>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(SessionDelegateIvars { shared });
        // SAFETY: NSObject's `init` has no arguments and returns the initialized
        // instance represented by `this`.
        unsafe { msg_send![super(this), init] }
    }
}

/// A persistent ephemeral URLSession configured only for fixed Google
/// endpoints. Session and callback state are safe to share across runner calls.
pub struct GoogleURLSessionHTTPClient {
    session: Retained<NSURLSession>,
    _delegate: Retained<URLSessionDelegateAdapter>,
    shared: Arc<SessionState>,
}

// SAFETY: NSURLSession is Send + Sync, and the retained delegate's only state
// is synchronized. URLSession's delegate and task APIs are designed for
// concurrent use from arbitrary threads.
unsafe impl Send for GoogleURLSessionHTTPClient {}
// SAFETY: All mutable fields used by requests are protected by Mutex; the
// immutable session handle is Foundation's thread-safe NSURLSession.
unsafe impl Sync for GoogleURLSessionHTTPClient {}

impl GoogleURLSessionHTTPClient {
    pub fn new() -> Self {
        let shared = Arc::new(SessionState::default());
        let delegate = URLSessionDelegateAdapter::new(Arc::clone(&shared));
        let queue = NSOperationQueue::new();
        queue.setMaxConcurrentOperationCount(1);

        let configuration = NSURLSessionConfiguration::ephemeralSessionConfiguration();
        configuration.setRequestCachePolicy(NSURLRequestCachePolicy::ReloadIgnoringLocalCacheData);
        configuration.setTimeoutIntervalForRequest(MAX_REQUEST_TIMEOUT.as_secs_f64());
        configuration.setTimeoutIntervalForResource(MAX_REQUEST_TIMEOUT.as_secs_f64());
        configuration.setHTTPShouldSetCookies(false);
        configuration.setHTTPCookieStorage(None);
        configuration.setURLCache(None::<&NSURLCache>);

        // SAFETY: `queue` is serial, and `delegate` is retained in `Self` for
        // the full session lifetime. Its callbacks synchronize all shared state.
        let session = unsafe {
            NSURLSession::sessionWithConfiguration_delegate_delegateQueue(
                &configuration,
                Some(ProtocolObject::from_ref(&*delegate)),
                Some(&queue),
            )
        };
        Self {
            session,
            _delegate: delegate,
            shared,
        }
    }
}

impl Default for GoogleURLSessionHTTPClient {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for GoogleURLSessionHTTPClient {
    fn drop(&mut self) {
        self.session.invalidateAndCancel();
    }
}

impl GoogleHttpClient for GoogleURLSessionHTTPClient {
    fn send(
        &self,
        request: &GoogleHttpRequest,
        output_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<GoogleHttpResponse, HttpFailure> {
        if cancellation.is_some_and(|token| token.check().is_err()) {
            return Err(HttpFailure::Cancelled);
        }
        let (endpoint, validated_url) = validate_request(request)?;
        validate_headers(request, endpoint)?;
        if output_limit == 0 {
            return Err(HttpFailure::OutputTooLarge);
        }

        let timeout = bounded_timeout(request.timeout).ok_or(HttpFailure::TimedOut)?;

        let ns_url = NSURL::URLWithString(&NSString::from_str(validated_url.as_str()))
            .ok_or(HttpFailure::Network)?;
        let mutable_request =
            objc2_foundation::NSMutableURLRequest::requestWithURL_cachePolicy_timeoutInterval(
                &ns_url,
                NSURLRequestCachePolicy::ReloadIgnoringLocalCacheData,
                timeout.as_secs_f64(),
            );
        mutable_request.setHTTPMethod(&NSString::from_str(request.method.as_str()));
        mutable_request.setHTTPShouldHandleCookies(false);
        for (name, value) in &request.headers {
            mutable_request.setValue_forHTTPHeaderField(
                Some(&NSString::from_str(value)),
                &NSString::from_str(name),
            );
        }
        if let Some(body) = &request.body {
            let body_data = NSData::with_bytes(body);
            mutable_request.setHTTPBody(Some(&body_data));
        }

        let flight = Arc::new(Flight::new(output_limit));
        let task = self.session.dataTaskWithRequest(&mutable_request);
        let task_id = task.taskIdentifier();
        self.shared.insert(task_id, Arc::clone(&flight));

        let cancellation_task = Arc::new(Mutex::new(Some(task.clone())));
        let registration = cancellation.and_then(|token| {
            let cancellation_task = Arc::clone(&cancellation_task);
            let cancellation_flight = Arc::clone(&flight);
            token.register(Arc::new(move || {
                cancellation_flight.set_failure(HttpFailure::Cancelled);
                if let Some(task) = lock_unpoisoned(&cancellation_task).as_ref() {
                    task.cancel();
                }
            }))
        });

        if let Some(failure) = flight.failure() {
            if let (Some(cancellation), Some(registration)) = (cancellation, registration) {
                cancellation.unregister(registration);
            }
            self.shared.remove(task_id);
            return Err(failure);
        }

        task.resume();
        let result = flight.wait(timeout, cancellation, registration.is_some());
        if result.is_err() {
            task.cancel();
        }
        if let (Some(cancellation), Some(registration)) = (cancellation, registration) {
            cancellation.unregister(registration);
        }
        self.shared.remove(task_id);
        result
    }
}

fn validate_request(request: &GoogleHttpRequest) -> Result<(Endpoint, Url), HttpFailure> {
    let url = Url::parse(&request.url).map_err(|_| HttpFailure::Network)?;
    let authority = url
        .as_str()
        .split_once("://")
        .map(|(_, remainder)| remainder.split(['/', '?', '#']).next().unwrap_or_default())
        .ok_or(HttpFailure::Network)?;
    if url.scheme() != "https"
        || authority.contains('@')
        || url.username() != ""
        || url.password().is_some()
        || url.fragment().is_some()
        || url.port().is_some_and(|port| port != 443)
    {
        return Err(HttpFailure::Network);
    }

    let endpoint = match (url.host_str(), url.path()) {
        (Some("www.googleapis.com"), path) if path.starts_with("/calendar/v3/") => {
            Endpoint::GoogleApi
        }
        (Some("tasks.googleapis.com"), path) if path.starts_with("/tasks/v1/") => {
            Endpoint::GoogleApi
        }
        (Some("oauth2.googleapis.com"), "/token") => Endpoint::OAuthToken,
        (Some("openidconnect.googleapis.com"), "/v1/userinfo") => Endpoint::UserInfo,
        (Some("lh3.googleusercontent.com"), path) if path.starts_with('/') => Endpoint::Avatar,
        _ => return Err(HttpFailure::Network),
    };
    if matches!(endpoint, Endpoint::OAuthToken | Endpoint::UserInfo) && url.query().is_some() {
        return Err(HttpFailure::Network);
    }

    let method_is_allowed = match endpoint {
        Endpoint::GoogleApi => true,
        Endpoint::OAuthToken => request.method == HttpMethod::Post,
        Endpoint::UserInfo | Endpoint::Avatar => request.method == HttpMethod::Get,
    };
    if !method_is_allowed {
        return Err(HttpFailure::Network);
    }
    Ok((endpoint, url))
}

fn bounded_timeout(timeout: Duration) -> Option<Duration> {
    let bounded = timeout.min(MAX_REQUEST_TIMEOUT);
    (!bounded.is_zero()).then_some(bounded)
}

fn validate_headers(request: &GoogleHttpRequest, endpoint: Endpoint) -> Result<(), HttpFailure> {
    let mut names = HashSet::new();
    let mut has_authorization = false;
    let mut content_type = None;
    for (name, value) in &request.headers {
        let normalized_name = name.to_ascii_lowercase();
        if !names.insert(normalized_name.clone())
            || !value.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
        {
            return Err(HttpFailure::Network);
        }

        match normalized_name.as_str() {
            "authorization" => {
                if value.len() > MAX_AUTHORIZATION_HEADER_BYTES
                    || !value
                        .get(..7)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("Bearer "))
                    || value.len() == 7
                    || value[7..].bytes().any(|byte| byte.is_ascii_whitespace())
                {
                    return Err(HttpFailure::Network);
                }
                has_authorization = true;
            }
            "content-type" => {
                if !value.eq_ignore_ascii_case("application/json")
                    && !value.eq_ignore_ascii_case("application/x-www-form-urlencoded")
                {
                    return Err(HttpFailure::Network);
                }
                content_type = Some(value.to_ascii_lowercase());
            }
            _ => return Err(HttpFailure::Network),
        }
    }

    let has_body = request.body.is_some();
    let valid_policy = match endpoint {
        Endpoint::GoogleApi => {
            has_authorization
                && matches!(
                    (has_body, content_type.as_deref()),
                    (false, None) | (true, Some("application/json"))
                )
        }
        Endpoint::OAuthToken => {
            !has_authorization
                && has_body
                && content_type.as_deref() == Some("application/x-www-form-urlencoded")
        }
        Endpoint::UserInfo => has_authorization && !has_body && content_type.is_none(),
        Endpoint::Avatar => !has_authorization && !has_body && content_type.is_none(),
    };

    valid_policy.then_some(()).ok_or(HttpFailure::Network)
}

fn receive_response(
    flight: &Flight,
    response: &objc2_foundation::NSURLResponse,
) -> ResponseDisposition {
    let Some(response) = response.downcast_ref::<NSHTTPURLResponse>() else {
        flight.set_failure(HttpFailure::Network);
        return ResponseDisposition::Cancel;
    };

    let Some(status_code) = u16::try_from(response.statusCode())
        .ok()
        .filter(|status| (100..=599).contains(status))
    else {
        flight.set_failure(HttpFailure::Network);
        return ResponseDisposition::Cancel;
    };

    let expected_length = response.expectedContentLength();
    if expected_length >= 0
        && usize::try_from(expected_length).map_or(true, |length| length > flight.output_limit)
    {
        flight.set_failure(HttpFailure::OutputTooLarge);
        return ResponseDisposition::Cancel;
    }

    let content_type = response
        .valueForHTTPHeaderField(&NSString::from_str("Content-Type"))
        .map(|value| value.to_string())
        .filter(|value| {
            value.len() <= 128 && value.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
        });

    let retry_after = response
        .valueForHTTPHeaderField(&NSString::from_str("Retry-After"))
        .map(|value| value.to_string())
        .filter(|value| {
            value.len() <= MAX_RETRY_AFTER_HEADER_BYTES
                && !value.bytes().any(|byte| byte.is_ascii_control())
        });

    let mut result = lock_unpoisoned(&flight.result);
    if result.failure.is_some() || result.complete {
        return ResponseDisposition::Cancel;
    }
    result.status_code = Some(status_code);
    if let Some(retry_after) = retry_after {
        result.headers.insert("retry-after".to_owned(), retry_after);
    }
    if let Some(content_type) = content_type {
        result
            .headers
            .insert("content-type".to_owned(), content_type);
    }
    ResponseDisposition::Allow
}

fn receive_data(flight: &Flight, task: &NSURLSessionDataTask, data: &NSData) {
    let chunk_len = data.length();
    let mut result = lock_unpoisoned(&flight.result);
    if result.failure.is_some() || result.complete {
        return;
    }
    let old_len = result.body.len();
    let Some(new_len) = bounded_new_length(old_len, chunk_len, flight.output_limit) else {
        result.failure = Some(HttpFailure::OutputTooLarge);
        flight.changed.notify_all();
        drop(result);
        task.cancel();
        return;
    };

    if chunk_len > 0 {
        result.body.resize(new_len, 0);
        // SAFETY: `resize` allocated a writable range `[old_len, new_len)`;
        // its length equals `data.length()`, and the URLSession callback keeps
        // `data` alive and immutable for this call. The cap was checked before
        // this allocation, so no response bytes beyond the configured limit
        // are retained.
        unsafe {
            let destination = result.body.as_mut_ptr().add(old_len);
            data.getBytes_length(
                NonNull::new_unchecked(destination.cast::<c_void>()),
                chunk_len,
            );
        }
    }
}

fn bounded_new_length(current: usize, chunk_len: usize, output_limit: usize) -> Option<usize> {
    current
        .checked_add(chunk_len)
        .filter(|new_len| *new_len <= output_limit)
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(url: &str, method: HttpMethod) -> GoogleHttpRequest {
        GoogleHttpRequest {
            operation: None,
            method,
            url: url.to_owned(),
            headers: BTreeMap::new(),
            body: None,
            timeout: Duration::from_secs(5),
        }
    }

    #[test]
    fn accepts_only_fixed_google_https_endpoints() {
        let api = request(
            "https://www.googleapis.com/calendar/v3/users/me/calendarList?maxResults=10",
            HttpMethod::Get,
        );
        assert_eq!(
            validate_request(&api).map(|(endpoint, _)| endpoint),
            Ok(Endpoint::GoogleApi)
        );

        let tasks = request(
            "https://tasks.googleapis.com/tasks/v1/users/@me/lists",
            HttpMethod::Get,
        );
        assert_eq!(
            validate_request(&tasks).map(|(endpoint, _)| endpoint),
            Ok(Endpoint::GoogleApi)
        );

        let token = request("https://oauth2.googleapis.com/token", HttpMethod::Post);
        assert_eq!(
            validate_request(&token).map(|(endpoint, _)| endpoint),
            Ok(Endpoint::OAuthToken)
        );

        let userinfo = request(
            "https://openidconnect.googleapis.com/v1/userinfo",
            HttpMethod::Get,
        );
        assert_eq!(
            validate_request(&userinfo).map(|(endpoint, _)| endpoint),
            Ok(Endpoint::UserInfo)
        );

        for url in [
            "http://www.googleapis.com/calendar/v3/calendars",
            "https://www.googleapis.com.evil.invalid/calendar/v3/calendars",
            "https://user@www.googleapis.com/calendar/v3/calendars",
            "https://www.googleapis.com:444/calendar/v3/calendars",
            "https://www.googleapis.com/calendar/v3/calendars#fragment",
            "https://evil.invalid/calendar/v3/calendars",
            "https://oauth2.googleapis.com/other",
            "https://oauth2.googleapis.com/token?grant_type=refresh_token",
            "https://openidconnect.googleapis.com/v1/userinfo?access_token=secret",
        ] {
            assert_eq!(
                validate_request(&request(url, HttpMethod::Get)),
                Err(HttpFailure::Network),
                "unexpectedly accepted {url}"
            );
        }
    }

    #[test]
    fn allows_oauth_form_body_and_rejects_credentials_on_other_hosts() {
        let mut token = request("https://oauth2.googleapis.com/token", HttpMethod::Post);
        token.headers.insert(
            "content-type".to_owned(),
            "application/x-www-form-urlencoded".to_owned(),
        );
        token.body = Some(b"grant_type=refresh_token".to_vec());
        assert_eq!(
            validate_request(&token).map(|(endpoint, _)| endpoint),
            Ok(Endpoint::OAuthToken)
        );
        assert_eq!(validate_headers(&token, Endpoint::OAuthToken), Ok(()));

        let mut avatar = request(
            "https://lh3.googleusercontent.com/a/synthetic-picture",
            HttpMethod::Get,
        );
        assert_eq!(
            validate_request(&avatar).map(|(endpoint, _)| endpoint),
            Ok(Endpoint::Avatar)
        );
        avatar.headers.insert(
            "authorization".to_owned(),
            "Bearer synthetic-token".to_owned(),
        );
        assert_eq!(
            validate_headers(&avatar, Endpoint::Avatar),
            Err(HttpFailure::Network)
        );
    }

    #[test]
    fn only_explicit_safe_headers_are_accepted() {
        let mut api = request(
            "https://www.googleapis.com/calendar/v3/calendars/primary/events",
            HttpMethod::Get,
        );
        api.headers.insert(
            "authorization".to_owned(),
            "Bearer synthetic-token".to_owned(),
        );
        assert_eq!(validate_headers(&api, Endpoint::GoogleApi), Ok(()));

        for (name, value) in [
            ("cookie", "session=synthetic"),
            ("host", "evil.invalid"),
            ("authorization", "Bearer synthetic\r\nHost: evil.invalid"),
            ("authorization", "Basic synthetic"),
        ] {
            api.headers.clear();
            api.headers.insert(name.to_owned(), value.to_owned());
            assert_eq!(
                validate_headers(&api, Endpoint::GoogleApi),
                Err(HttpFailure::Network)
            );
        }
    }

    #[test]
    fn streaming_limit_is_checked_before_appending_each_chunk() {
        let mut body = b"abc".to_vec();
        assert_eq!(bounded_new_length(body.len(), 2, 5), Some(5));
        body.extend_from_slice(b"de");
        assert_eq!(body, b"abcde");
        assert_eq!(bounded_new_length(body.len(), 1, 5), None);
        assert_eq!(body, b"abcde");
        assert_eq!(bounded_new_length(usize::MAX, 1, usize::MAX), None);
    }

    #[test]
    fn redirect_failure_is_preserved_when_urlsession_finishes() {
        let flight = Flight::new(32);
        flight.set_failure(HttpFailure::Redirected);
        flight.set_failure(HttpFailure::Network);
        assert_eq!(flight.failure(), Some(HttpFailure::Redirected));
    }

    #[test]
    fn timeout_is_clamped_and_ephemeral_configuration_has_no_cache_or_cookies() {
        assert_eq!(
            bounded_timeout(Duration::from_secs(600)),
            Some(MAX_REQUEST_TIMEOUT)
        );
        assert_eq!(bounded_timeout(Duration::ZERO), None);

        let client = GoogleURLSessionHTTPClient::new();
        let configuration = client.session.configuration();
        assert_eq!(
            configuration.requestCachePolicy(),
            NSURLRequestCachePolicy::ReloadIgnoringLocalCacheData
        );
        assert!(!configuration.HTTPShouldSetCookies());
        assert!(configuration.HTTPCookieStorage().is_none());
        assert!(configuration.URLCache().is_none());
    }
}
