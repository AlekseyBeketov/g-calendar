//! Privacy-safe instrumentation for the shared Google request boundary.

use crate::diagnostics::{
    DiagnosticEvent, DiagnosticOutcome, DiagnosticsLogger, OAuthDiagnosticFailure,
};
use crate::google_mutations::{MutationDiagnosticOutcome, MutationDiagnosticsObserver};
use crate::google_request::{GoogleOperation, GoogleRequest};
use crate::google_runner::{
    GoogleHttpClient, GoogleHttpRequest, GoogleHttpResponse, GoogleRunnerError, HttpFailure,
    ProcessResult, ReadCancellation,
};
use crate::google_service::GoogleRequestExecutor;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Adds safe operation-level request records to the application's shared HTTP
/// boundary. OAuth failures have their own typed record at the validation
/// boundary; raw OAuth requests and provider responses remain excluded.
pub struct DiagnosticGoogleHttpClient {
    inner: Arc<dyn GoogleHttpClient>,
    diagnostics: Arc<DiagnosticsLogger>,
}

impl DiagnosticGoogleHttpClient {
    pub fn new(inner: Arc<dyn GoogleHttpClient>, diagnostics: Arc<DiagnosticsLogger>) -> Self {
        Self { inner, diagnostics }
    }
}

impl GoogleHttpClient for DiagnosticGoogleHttpClient {
    fn send(
        &self,
        request: &GoogleHttpRequest,
        output_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<GoogleHttpResponse, HttpFailure> {
        let Some(operation) = request.operation else {
            return self.inner.send(request, output_limit, cancellation);
        };

        self.diagnostics
            .record(DiagnosticEvent::RequestStarted, Some(operation), None, None);
        let start = Instant::now();
        let result = self.inner.send(request, output_limit, cancellation);
        let outcome = http_outcome(&result, is_mutation(operation));
        self.diagnostics.record(
            DiagnosticEvent::RequestFinished,
            Some(operation),
            Some(outcome),
            Some(elapsed_milliseconds(start.elapsed())),
        );
        result
    }

    fn record_oauth_failure(&self, failure: OAuthDiagnosticFailure) {
        self.diagnostics.record_oauth_failure(failure);
    }
}

fn http_outcome(
    result: &Result<GoogleHttpResponse, HttpFailure>,
    mutation: bool,
) -> DiagnosticOutcome {
    match result {
        Ok(response) if (200..300).contains(&response.status_code) => DiagnosticOutcome::Success,
        Ok(response) if mutation && response.status_code >= 500 => {
            DiagnosticOutcome::PendingVerification
        }
        Ok(_) => DiagnosticOutcome::Failure,
        Err(HttpFailure::Cancelled) => DiagnosticOutcome::Cancelled,
        Err(HttpFailure::TimedOut | HttpFailure::Network | HttpFailure::Redirected) if mutation => {
            DiagnosticOutcome::PendingVerification
        }
        Err(HttpFailure::TimedOut) => DiagnosticOutcome::Timeout,
        Err(HttpFailure::OutputTooLarge) if mutation => DiagnosticOutcome::PendingVerification,
        Err(HttpFailure::OutputTooLarge) => DiagnosticOutcome::InvalidResponse,
        Err(HttpFailure::Network | HttpFailure::Redirected) => DiagnosticOutcome::Failure,
    }
}

/// Records only fixed operation/status categories and elapsed time around a
/// request executor. Request parameters, bodies and provider output stay out
/// of local logs.
pub struct DiagnosticGoogleRequestExecutor<'a> {
    inner: &'a dyn GoogleRequestExecutor,
    diagnostics: &'a DiagnosticsLogger,
}

impl<'a> DiagnosticGoogleRequestExecutor<'a> {
    pub fn new(inner: &'a dyn GoogleRequestExecutor, diagnostics: &'a DiagnosticsLogger) -> Self {
        Self { inner, diagnostics }
    }
}

impl GoogleRequestExecutor for DiagnosticGoogleRequestExecutor<'_> {
    fn execute(
        &self,
        request: &GoogleRequest,
        timeout: Duration,
        output_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<ProcessResult, GoogleRunnerError> {
        let operation = request.operation();
        self.diagnostics
            .record(DiagnosticEvent::RequestStarted, Some(operation), None, None);

        let start = Instant::now();
        let result = self
            .inner
            .execute(request, timeout, output_limit, cancellation);
        let duration_ms = elapsed_milliseconds(start.elapsed());
        let outcome = request_outcome(&result);
        self.diagnostics.record(
            DiagnosticEvent::RequestFinished,
            Some(operation),
            Some(outcome),
            Some(duration_ms),
        );
        result
    }
}

/// Writes mutation outcomes only when the application reports the final
/// service result, which is after exact read-back has completed.
pub struct DiagnosticGoogleMutationObserver {
    diagnostics: Arc<DiagnosticsLogger>,
}

impl DiagnosticGoogleMutationObserver {
    pub fn new(diagnostics: Arc<DiagnosticsLogger>) -> Self {
        Self { diagnostics }
    }
}

impl MutationDiagnosticsObserver for DiagnosticGoogleMutationObserver {
    fn mutation_finished(
        &self,
        operation: GoogleOperation,
        outcome: MutationDiagnosticOutcome,
        duration: Option<Duration>,
    ) {
        let outcome = match outcome {
            MutationDiagnosticOutcome::Verified => DiagnosticOutcome::Success,
            MutationDiagnosticOutcome::PendingVerification => {
                DiagnosticOutcome::PendingVerification
            }
            MutationDiagnosticOutcome::Rejected => DiagnosticOutcome::Rejected,
            MutationDiagnosticOutcome::Failure => DiagnosticOutcome::Failure,
            MutationDiagnosticOutcome::Cancelled => DiagnosticOutcome::Cancelled,
            MutationDiagnosticOutcome::Timeout => DiagnosticOutcome::Timeout,
            MutationDiagnosticOutcome::InvalidResponse => DiagnosticOutcome::InvalidResponse,
        };
        self.diagnostics.record(
            DiagnosticEvent::MutationFinished,
            Some(operation),
            Some(outcome),
            duration.map(elapsed_milliseconds),
        );
    }
}

fn is_mutation(operation: GoogleOperation) -> bool {
    matches!(
        operation,
        GoogleOperation::CalendarInsert
            | GoogleOperation::EventInsert
            | GoogleOperation::EventPatch
            | GoogleOperation::EventDelete
            | GoogleOperation::TaskListInsert
            | GoogleOperation::TaskListPatch
            | GoogleOperation::TaskListDelete
            | GoogleOperation::TaskInsert
            | GoogleOperation::TaskPatch
            | GoogleOperation::TaskMove
            | GoogleOperation::TaskReorder
            | GoogleOperation::TaskDelete
    )
}

fn request_outcome(result: &Result<ProcessResult, GoogleRunnerError>) -> DiagnosticOutcome {
    match result {
        Ok(response) if response.exit_code == 0 => DiagnosticOutcome::Success,
        Ok(_) => DiagnosticOutcome::Failure,
        Err(GoogleRunnerError::ReadCancelled)
        | Err(GoogleRunnerError::MutationUnsubmitted(
            crate::google_runner::UnsubmittedReason::Cancelled,
        )) => DiagnosticOutcome::Cancelled,
        Err(GoogleRunnerError::DeadlineExceeded)
        | Err(GoogleRunnerError::MutationUnsubmitted(
            crate::google_runner::UnsubmittedReason::DeadlineExceeded,
        ))
        | Err(GoogleRunnerError::MutationOutcomeUnknown(
            crate::google_runner::UnknownOutcomeReason::DeadlineExceeded,
        )) => DiagnosticOutcome::Timeout,
        Err(GoogleRunnerError::ResponseTooLarge)
        | Err(GoogleRunnerError::MutationOutcomeUnknown(
            crate::google_runner::UnknownOutcomeReason::ResponseTooLarge,
        )) => DiagnosticOutcome::InvalidResponse,
        Err(GoogleRunnerError::MutationOutcomeUnknown(_)) => DiagnosticOutcome::PendingVerification,
        Err(GoogleRunnerError::Request(_))
        | Err(GoogleRunnerError::InvalidInvocation)
        | Err(GoogleRunnerError::MutationUnsubmitted(_)) => DiagnosticOutcome::Rejected,
        Err(GoogleRunnerError::Token(_)) | Err(GoogleRunnerError::Http(_)) => {
            DiagnosticOutcome::Failure
        }
    }
}

fn elapsed_milliseconds(duration: Duration) -> i64 {
    duration.as_millis().min(i64::MAX as u128) as i64
}

#[cfg(test)]
mod tests {
    use super::{
        DiagnosticGoogleHttpClient, DiagnosticGoogleMutationObserver,
        DiagnosticGoogleRequestExecutor,
    };
    use crate::diagnostics::DiagnosticsLogger;
    use crate::google_mutations::{
        GoogleMutationError, GoogleMutationResult, MutationDiagnosticOutcome,
        MutationDiagnosticsObserver,
    };
    use crate::google_request::{GoogleOperation, GoogleRequest, MutationAuthorization};
    use crate::google_runner::{
        GoogleHttpClient, GoogleHttpRequest, GoogleHttpResponse, GoogleRunnerError, HttpFailure,
        ProcessResult, ReadCancellation,
    };
    use crate::google_service::GoogleRequestExecutor;
    use serde_json::{Value, json};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    struct FixtureDirectory(PathBuf);

    impl FixtureDirectory {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            Self(std::env::temp_dir().join(format!(
                "g-calendar-google-diagnostics-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            )))
        }
    }

    impl Drop for FixtureDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct FakeExecutor(Result<ProcessResult, GoogleRunnerError>);

    impl GoogleRequestExecutor for FakeExecutor {
        fn execute(
            &self,
            _request: &GoogleRequest,
            _timeout: Duration,
            _output_limit: usize,
            _cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<ProcessResult, GoogleRunnerError> {
            self.0.clone()
        }
    }

    struct FakeHttp(Result<GoogleHttpResponse, HttpFailure>);

    impl GoogleHttpClient for FakeHttp {
        fn send(
            &self,
            _request: &GoogleHttpRequest,
            _output_limit: usize,
            _cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<GoogleHttpResponse, HttpFailure> {
            self.0.clone()
        }
    }

    fn read_request() -> GoogleRequest {
        GoogleRequest::new(GoogleOperation::CalendarList, json!({}), None)
    }

    fn write_request() -> GoogleRequest {
        GoogleRequest::authorized(
            GoogleOperation::EventInsert,
            json!({"calendarId":"calendar-1", "sendUpdates":"none"}),
            Some(json!({"summary":"PRIVATE EVENT TITLE", "description":"PRIVATE BODY"})),
            MutationAuthorization::UserSave,
        )
    }

    fn write_http_request() -> GoogleHttpRequest {
        GoogleHttpRequest {
            operation: Some(GoogleOperation::EventInsert),
            method: crate::google_request::HttpMethod::Post,
            url: "https://www.googleapis.com/calendar/v3/calendars/private/events".to_owned(),
            headers: std::collections::BTreeMap::from([(
                "authorization".to_owned(),
                "Bearer PRIVATE TOKEN".to_owned(),
            )]),
            body: Some(b"PRIVATE EVENT TITLE".to_vec()),
            timeout: Duration::from_secs(5),
        }
    }

    fn record_lines(directory: &FixtureDirectory) -> Vec<Value> {
        fs::read_dir(&directory.0)
            .unwrap()
            .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
            .flat_map(|contents| {
                contents
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect::<Vec<Value>>()
            })
            .collect()
    }

    #[test]
    fn read_logging_keeps_only_safe_fixed_fields() {
        let directory = FixtureDirectory::new();
        let diagnostics = DiagnosticsLogger::new(&directory.0, true).unwrap();
        let executor = FakeExecutor(Ok(ProcessResult {
            exit_code: 0,
            stdout: b"{}".to_vec(),
            stderr: Vec::new(),
        }));
        let instrumented = DiagnosticGoogleRequestExecutor::new(&executor, &diagnostics);

        assert!(
            instrumented
                .execute(&read_request(), Duration::from_secs(5), 1024, None)
                .is_ok()
        );
        diagnostics.flush().unwrap();

        let records = record_lines(&directory);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["event"], "requestStarted");
        assert_eq!(records[1]["event"], "requestFinished");
        assert_eq!(records[1]["outcome"], "success");
        for record in records {
            assert!(record.get("operation").is_some());
            assert!(
                record
                    .get("duration_ms")
                    .is_none_or(|value| value.is_number())
            );
            assert!(record.get("summary").is_none());
            assert!(record.get("body").is_none());
        }
    }

    #[test]
    fn mutation_and_uncertain_error_records_never_include_request_payloads() {
        let directory = FixtureDirectory::new();
        let diagnostics = DiagnosticsLogger::new(&directory.0, true).unwrap();
        let executor = FakeExecutor(Err(GoogleRunnerError::MutationOutcomeUnknown(
            crate::google_runner::UnknownOutcomeReason::DeadlineExceeded,
        )));
        let instrumented = DiagnosticGoogleRequestExecutor::new(&executor, &diagnostics);

        assert!(matches!(
            instrumented.execute(&write_request(), Duration::from_secs(5), 1024, None),
            Err(GoogleRunnerError::MutationOutcomeUnknown(_))
        ));
        diagnostics.flush().unwrap();

        let records = record_lines(&directory);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["event"], "requestStarted");
        assert_eq!(records[1]["event"], "requestFinished");
        assert_eq!(records[1]["outcome"], "timeout");
        let text = records.iter().map(Value::to_string).collect::<String>();
        assert!(!text.contains("PRIVATE EVENT TITLE"));
        assert!(!text.contains("PRIVATE BODY"));
    }

    #[test]
    fn typed_mutation_observer_records_only_verified_and_pending_categories() {
        let directory = FixtureDirectory::new();
        let diagnostics = Arc::new(DiagnosticsLogger::new(&directory.0, true).unwrap());
        let observer = DiagnosticGoogleMutationObserver::new(Arc::clone(&diagnostics));

        observer.mutation_finished(
            GoogleOperation::EventInsert,
            MutationDiagnosticOutcome::Verified,
            Some(Duration::from_millis(17)),
        );
        let uncertain_result: Result<GoogleMutationResult, GoogleMutationError> =
            Err(GoogleMutationError::OutcomeUnknown);
        observer.mutation_finished(
            GoogleOperation::TaskDelete,
            MutationDiagnosticOutcome::from_result(&uncertain_result),
            None,
        );
        diagnostics.flush().unwrap();

        let records = record_lines(&directory);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["event"], "mutationFinished");
        assert_eq!(records[0]["operation"], "calendar.events.insert");
        assert_eq!(records[0]["outcome"], "success");
        assert_eq!(records[0]["duration_ms"], 17);
        assert_eq!(records[1]["event"], "mutationFinished");
        assert_eq!(records[1]["operation"], "tasks.tasks.delete");
        assert_eq!(records[1]["outcome"], "pendingVerification");
        assert!(records[1].get("duration_ms").is_none());
        for record in &records {
            assert!(record.get("title").is_none());
            assert!(record.get("body").is_none());
            assert!(record.get("resource_id").is_none());
        }
    }

    #[test]
    fn oauth_failures_distinguish_provider_rejection_network_and_missing_token_without_secrets() {
        use crate::google_credentials::GoogleOAuthCredential;
        use crate::google_oauth::{GoogleOAuthAccessTokenProvider, GoogleOAuthClientConfiguration};
        use crate::google_runner::{GoogleAccessTokenProvider, TokenFailure};

        let response = |status_code, body: &str| {
            Ok(GoogleHttpResponse {
                status_code,
                headers: std::collections::BTreeMap::new(),
                body: body.as_bytes().to_vec(),
            })
        };
        let fixtures = [
            (
                response(
                    400,
                    r#"{"error":"invalid_grant","error_description":"SECRET DESCRIPTION"}"#,
                ),
                Some(400),
                "invalid_grant",
            ),
            (
                response(
                    401,
                    r#"{"error":"invalid_client","error_description":"SECRET DESCRIPTION"}"#,
                ),
                Some(401),
                "invalid_client",
            ),
            (
                response(400, r#"{"error":"SECRET PROVIDER STRING"}"#),
                Some(400),
                "httpError",
            ),
            (
                response(503, "SECRET PROVIDER HTML"),
                Some(503),
                "httpError",
            ),
            (Err(HttpFailure::Network), None, "network"),
            (
                response(
                    200,
                    r#"{"token_type":"Bearer","expires_in":3600,"refresh_token":"SECRET TOKEN"}"#,
                ),
                Some(200),
                "missingAccessToken",
            ),
        ];
        for (result, status, reason) in fixtures {
            let directory = FixtureDirectory::new();
            let diagnostics = Arc::new(DiagnosticsLogger::new(&directory.0, true).unwrap());
            let client = Arc::new(DiagnosticGoogleHttpClient::new(
                Arc::new(FakeHttp(result)),
                Arc::clone(&diagnostics),
            ));
            let client_id = "synthetic.apps.googleusercontent.com";
            let configuration = GoogleOAuthClientConfiguration::bundled(client_id).unwrap();
            let credential = GoogleOAuthCredential::new(
                client_id.to_owned(),
                "SECRET SUBJECT".to_owned(),
                "SECRET REFRESH TOKEN".to_owned(),
            );
            let provider = GoogleOAuthAccessTokenProvider::new(configuration, credential, client);
            assert_eq!(
                provider.access_token(false, std::time::Instant::now() + Duration::from_secs(5)),
                Err(TokenFailure::Authentication)
            );
            diagnostics.flush().unwrap();

            let records = record_lines(&directory);
            assert_eq!(records.len(), 1);
            let record = &records[0];
            assert_eq!(record["event"], "oauthFailed");
            assert_eq!(record["outcome"], "failure");
            assert_eq!(record["oauthStage"], "token");
            assert_eq!(record["reason"], reason);
            assert_eq!(record.get("httpStatus").and_then(Value::as_u64), status);
            assert!(record.as_object().unwrap().keys().all(|key| {
                [
                    "time",
                    "event",
                    "outcome",
                    "oauthStage",
                    "httpStatus",
                    "reason",
                ]
                .contains(&key.as_str())
            }));
            assert!(!record.to_string().contains("SECRET"));
        }
    }

    #[test]
    fn userinfo_failures_distinguish_the_stage_and_preserve_timeout_behavior() {
        use crate::google_oauth::GoogleOAuthEndpoint;
        use crate::google_runner::TokenFailure;

        let fixtures = [
            (
                Err(HttpFailure::TimedOut),
                TokenFailure::TimedOut,
                "timeout",
            ),
            (
                Ok(GoogleHttpResponse {
                    status_code: 200,
                    headers: std::collections::BTreeMap::new(),
                    body: br#"{"name":"SECRET NAME"}"#.to_vec(),
                }),
                TokenFailure::Authentication,
                "invalidResponse",
            ),
        ];
        for (result, expected, reason) in fixtures {
            let directory = FixtureDirectory::new();
            let diagnostics = Arc::new(DiagnosticsLogger::new(&directory.0, true).unwrap());
            let client = DiagnosticGoogleHttpClient::new(
                Arc::new(FakeHttp(result)),
                Arc::clone(&diagnostics),
            );
            assert_eq!(
                GoogleOAuthEndpoint::user_info(
                    &client,
                    "SECRET ACCESS TOKEN",
                    std::time::Instant::now() + Duration::from_secs(5)
                )
                .unwrap_err(),
                expected,
            );
            diagnostics.flush().unwrap();
            let records = record_lines(&directory);
            assert_eq!(records.len(), 1);
            assert_eq!(records[0]["event"], "oauthFailed");
            assert_eq!(records[0]["oauthStage"], "userInfo");
            assert_eq!(records[0]["reason"], reason);
            assert!(!records[0].to_string().contains("SECRET"));
        }
    }

    #[test]
    fn shared_http_adapter_records_fixed_categories_and_omits_raw_oauth_or_private_data() {
        let directory = FixtureDirectory::new();
        let diagnostics = Arc::new(DiagnosticsLogger::new(&directory.0, true).unwrap());
        let inner = Arc::new(FakeHttp(Ok(GoogleHttpResponse {
            status_code: 503,
            headers: std::collections::BTreeMap::new(),
            body: b"PRIVATE PROVIDER RESPONSE".to_vec(),
        })));
        let client = DiagnosticGoogleHttpClient::new(inner, Arc::clone(&diagnostics));

        assert!(client.send(&write_http_request(), 1024, None).is_ok());
        let oauth = GoogleHttpRequest {
            operation: None,
            method: crate::google_request::HttpMethod::Post,
            url: "https://oauth2.googleapis.com/token".to_owned(),
            headers: std::collections::BTreeMap::new(),
            body: Some(b"PRIVATE OAUTH BODY".to_vec()),
            timeout: Duration::from_secs(5),
        };
        assert!(client.send(&oauth, 1024, None).is_ok());
        diagnostics.flush().unwrap();

        let records = record_lines(&directory);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["event"], "requestStarted");
        assert_eq!(records[1]["event"], "requestFinished");
        assert_eq!(records[1]["operation"], "calendar.events.insert");
        assert_eq!(records[1]["outcome"], "pendingVerification");
        let text = records.iter().map(Value::to_string).collect::<String>();
        for secret in [
            "private/events",
            "PRIVATE TOKEN",
            "PRIVATE EVENT TITLE",
            "PRIVATE PROVIDER RESPONSE",
            "PRIVATE OAUTH BODY",
        ] {
            assert!(!text.contains(secret));
        }
    }
}
