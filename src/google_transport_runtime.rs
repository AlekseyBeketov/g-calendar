//! Owning REST and `gws` request executors selected by the application shell.
//!
//! Constructing this runtime only stores adapters and credentials. It does
//! not resolve an executable or start a process; callers pass an already
//! resolved absolute `gws` path to [`GoogleTransportRuntime::new_gws`].

use crate::diagnostics::DiagnosticsLogger;
use crate::google_account_avatar::{AccountAvatarRequest, AvatarLoadTag};
use crate::google_credentials::GoogleOAuthCredential;
use crate::google_diagnostics_adapter::DiagnosticGoogleRequestExecutor;
use crate::google_gws::GoogleGwsExecutor;
use crate::google_oauth::{GoogleOAuthAccessTokenProvider, GoogleOAuthClientConfiguration};
use crate::google_request::{GoogleRequest, GoogleRequestBuilder, GoogleRequestError, HttpMethod};
use crate::google_runner::{
    GoogleHttpClient, GoogleRESTRunner, GoogleRunnerError, ProcessResult, ReadCancellation,
    SystemRetryJitter, SystemRunnerClock,
};
use crate::google_service::GoogleRequestExecutor;
use crate::google_transport::GoogleTransportKind;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

enum TransportExecutor {
    Rest {
        http: Arc<dyn GoogleHttpClient>,
        tokens: Arc<GoogleOAuthAccessTokenProvider>,
    },
    Gws(GoogleGwsExecutor),
}

/// A thread-safe executor that owns the selected Google transport.
///
/// The application shell can keep one instance and pass it to the shared
/// Calendar/Tasks read and mutation services through [`GoogleRequestExecutor`].
pub struct GoogleTransportRuntime {
    executor: TransportExecutor,
    diagnostics: Option<Arc<DiagnosticsLogger>>,
    avatar_load: AvatarLoadTag,
}

impl GoogleTransportRuntime {
    /// Builds the direct REST transport and binds token refreshes to the
    /// supplied account credential and HTTP client.
    pub fn new_rest(
        http: Arc<dyn GoogleHttpClient>,
        configuration: GoogleOAuthClientConfiguration,
        credential: GoogleOAuthCredential,
    ) -> Self {
        let tokens = Arc::new(GoogleOAuthAccessTokenProvider::new(
            configuration,
            credential,
            Arc::clone(&http),
        ));
        Self {
            executor: TransportExecutor::Rest { http, tokens },
            diagnostics: None,
            avatar_load: AvatarLoadTag::default(),
        }
    }

    /// Builds the `gws` transport for an executable path already selected by
    /// the preference resolver. This constructor does not inspect or launch
    /// the executable; validation happens immediately before request launch.
    pub fn new_gws(resolved_executable: impl Into<PathBuf>) -> Self {
        Self::with_gws_executor(GoogleGwsExecutor::new(resolved_executable))
    }

    /// Injects an already configured `gws` executor, including synthetic
    /// process adapters used by tests.
    pub fn with_gws_executor(executor: GoogleGwsExecutor) -> Self {
        Self {
            executor: TransportExecutor::Gws(executor),
            diagnostics: None,
            avatar_load: AvatarLoadTag::default(),
        }
    }

    /// Adds privacy-safe operation and timing records around `gws` requests.
    /// REST requests are already observed at their HTTP boundary.
    pub fn with_diagnostics(mut self, diagnostics: Arc<DiagnosticsLogger>) -> Self {
        self.diagnostics = Some(diagnostics);
        self
    }

    /// Reuse the verified profile from the REST token refresh; no new
    /// identity request, network operation or additional scope here.
    pub(crate) fn take_avatar_request(&self) -> Option<(AvatarLoadTag, AccountAvatarRequest)> {
        let TransportExecutor::Rest { http, tokens } = &self.executor else {
            return None;
        };
        let picture = tokens.verified_avatar_url()?;
        self.avatar_load.start_once().then(|| {
            (
                self.avatar_load.clone(),
                AccountAvatarRequest::new(Arc::clone(http), picture),
            )
        })
    }

    pub(crate) fn owns_avatar_load(&self, tag: &AvatarLoadTag) -> bool {
        self.avatar_load.is_same_session(tag)
    }

    pub const fn kind(&self) -> GoogleTransportKind {
        match self.executor {
            TransportExecutor::Rest { .. } => GoogleTransportKind::Rest,
            TransportExecutor::Gws(_) => GoogleTransportKind::Gws,
        }
    }
}

impl GoogleRequestExecutor for GoogleTransportRuntime {
    fn execute(
        &self,
        request: &GoogleRequest,
        timeout: Duration,
        output_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<ProcessResult, GoogleRunnerError> {
        match &self.executor {
            TransportExecutor::Rest { http, tokens } => {
                let clock = SystemRunnerClock;
                let jitter = SystemRetryJitter;
                let runner = GoogleRESTRunner::new(http.as_ref(), tokens.as_ref(), &clock, &jitter);
                GoogleRequestExecutor::execute(
                    &runner,
                    request,
                    timeout,
                    output_limit,
                    cancellation,
                )
            }
            TransportExecutor::Gws(executor) => match &self.diagnostics {
                Some(diagnostics) => {
                    let observed =
                        DiagnosticGoogleRequestExecutor::new(executor, diagnostics.as_ref());
                    GoogleRequestExecutor::execute(
                        &observed,
                        request,
                        timeout,
                        output_limit,
                        cancellation,
                    )
                }
                None => GoogleRequestExecutor::execute(
                    executor,
                    request,
                    timeout,
                    output_limit,
                    cancellation,
                ),
            },
        }
    }
}

/// A preview executor can only send a typed Calendar/Tasks GET. The underlying
/// REST client may refresh its OAuth access token in memory, but it never
/// receives a Calendar/Tasks mutation, even if a future UI emits one.
pub(crate) struct ReadOnlyGoogleExecutor<E>(pub E);

impl<E: GoogleRequestExecutor> GoogleRequestExecutor for ReadOnlyGoogleExecutor<E> {
    fn execute(
        &self,
        request: &GoogleRequest,
        timeout: Duration,
        output_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<ProcessResult, GoogleRunnerError> {
        let built = GoogleRequestBuilder::build(request).map_err(GoogleRunnerError::Request)?;
        if built.method != HttpMethod::Get {
            return Err(GoogleRunnerError::Request(
                GoogleRequestError::ForbiddenOperation,
            ));
        }
        self.0.execute(request, timeout, output_limit, cancellation)
    }
}

#[cfg(test)]
mod tests {
    use super::GoogleTransportRuntime;
    use crate::google_credentials::GoogleOAuthCredential;
    use crate::google_gws::{GoogleGwsExecutor, GwsProcessFailure, GwsProcessLaunching};
    use crate::google_oauth::{GOOGLE_TOKEN_URI, GoogleOAuthClientConfiguration};
    use crate::google_request::{GoogleOperation, GoogleRequest};
    use crate::google_runner::{
        GoogleHttpClient, GoogleHttpRequest, GoogleHttpResponse, HttpFailure, ProcessResult,
        ReadCancellation,
    };
    use crate::google_service::GoogleRequestExecutor;
    use crate::google_transport::GoogleTransportKind;
    use serde_json::json;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const CLIENT_ID: &str = "synthetic.apps.googleusercontent.com";

    type RestCall = (Option<GoogleOperation>, String, Option<String>);

    #[derive(Default)]
    struct SyntheticRestHttp {
        calls: Mutex<Vec<RestCall>>,
    }

    impl GoogleHttpClient for SyntheticRestHttp {
        fn send(
            &self,
            request: &GoogleHttpRequest,
            _output_limit: usize,
            _cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<GoogleHttpResponse, HttpFailure> {
            self.calls.lock().unwrap().push((
                request.operation,
                request.url.clone(),
                request.headers.get("authorization").cloned(),
            ));
            let body = if request.url == GOOGLE_TOKEN_URI {
                br#"{"access_token":"synthetic-access","token_type":"Bearer","expires_in":3600}"#
                    .to_vec()
            } else if request.url == "https://openidconnect.googleapis.com/v1/userinfo" {
                br#"{"sub":"synthetic-subject"}"#.to_vec()
            } else if request.operation == Some(GoogleOperation::CalendarList) {
                br#"{"items":[{"id":"primary","summary":"Synthetic"}]}"#.to_vec()
            } else {
                return Err(HttpFailure::Network);
            };
            Ok(GoogleHttpResponse {
                status_code: 200,
                headers: Default::default(),
                body,
            })
        }
    }

    struct AvatarRestFixture {
        subject: &'static str,
        calls: Mutex<Vec<RestCall>>,
    }

    impl GoogleHttpClient for AvatarRestFixture {
        fn send(
            &self,
            request: &GoogleHttpRequest,
            output_limit: usize,
            _cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<GoogleHttpResponse, HttpFailure> {
            use crate::google_request::HttpMethod;
            use std::{collections::BTreeMap, io::Cursor};

            self.calls.lock().unwrap().push((
                request.operation,
                request.url.clone(),
                request.headers.get("authorization").cloned(),
            ));
            let mut headers = BTreeMap::new();
            let body = match request.url.as_str() {
                GOOGLE_TOKEN_URI => {
                    br#"{"access_token":"synthetic-access","token_type":"Bearer","expires_in":3600}"#.to_vec()
                }
                "https://openidconnect.googleapis.com/v1/userinfo" => {
                    serde_json::to_vec(&json!({
                        "sub": self.subject,
                        "picture": "https://lh3.googleusercontent.com/a/fixture"
                    })).unwrap()
                }
                "https://lh3.googleusercontent.com/a/fixture" => {
                    assert_eq!(request.method, HttpMethod::Get);
                    assert!(request.headers.is_empty() && request.body.is_none());
                    assert!(request.operation.is_none());
                    assert_eq!(output_limit, 1_048_576);
                    headers.insert("content-type".to_owned(), "image/png".to_owned());
                    let mut image = Cursor::new(Vec::new());
                    image::DynamicImage::new_rgba8(4, 4)
                        .write_to(&mut image, image::ImageFormat::Png)
                        .unwrap();
                    image.into_inner()
                }
                _ if request.operation == Some(GoogleOperation::CalendarList) => br#"{"items":[]}"#.to_vec(),
                _ => return Err(HttpFailure::Network),
            };
            Ok(GoogleHttpResponse {
                status_code: 200,
                headers,
                body,
            })
        }
    }

    #[test]
    fn avatar_uses_one_existing_verified_userinfo_and_no_bearer_on_photo_request() {
        use crate::google_oauth::GOOGLE_PROFILE_SCOPE;

        let mut credential = GoogleOAuthCredential::new(
            CLIENT_ID.to_owned(),
            "synthetic-subject".to_owned(),
            "synthetic-refresh".to_owned(),
        );
        credential
            .granted_scopes
            .push(GOOGLE_PROFILE_SCOPE.to_owned());
        let client = Arc::new(AvatarRestFixture {
            subject: "synthetic-subject",
            calls: Mutex::default(),
        });
        let config = GoogleOAuthClientConfiguration::bundled(CLIENT_ID).unwrap();
        let other =
            GoogleTransportRuntime::new_rest(client.clone(), config.clone(), credential.clone());
        let runtime = GoogleTransportRuntime::new_rest(client.clone(), config, credential);
        assert!(runtime.take_avatar_request().is_none());
        assert!(client.calls.lock().unwrap().is_empty());
        runtime
            .execute(&calendar_list_request(), Duration::from_secs(5), 4096, None)
            .unwrap();

        let (tag, request) = runtime.take_avatar_request().unwrap();
        assert!(runtime.owns_avatar_load(&tag));
        assert!(!other.owns_avatar_load(&tag));
        assert!(request.load().is_some());
        assert!(runtime.take_avatar_request().is_none());
        let calls = client.calls.lock().unwrap();
        assert_eq!(calls.len(), 4);
        assert_eq!(
            calls[1].1,
            "https://openidconnect.googleapis.com/v1/userinfo"
        );
        assert_eq!(calls[1].2.as_deref(), Some("Bearer synthetic-access"));
        assert_eq!(calls[3].1, "https://lh3.googleusercontent.com/a/fixture");
        assert!(calls[3].2.is_none());
    }

    #[test]
    fn avatar_is_not_available_without_profile_scope_or_a_matching_subject() {
        use crate::google_oauth::GOOGLE_PROFILE_SCOPE;

        for (subject, profile_scope, calendar_success) in [
            ("synthetic-subject", false, true),
            ("different-subject", true, false),
        ] {
            let client = Arc::new(AvatarRestFixture {
                subject,
                calls: Mutex::default(),
            });
            let config = GoogleOAuthClientConfiguration::bundled(CLIENT_ID).unwrap();
            let mut credential = GoogleOAuthCredential::new(
                CLIENT_ID.to_owned(),
                "synthetic-subject".to_owned(),
                "synthetic-refresh".to_owned(),
            );
            if profile_scope {
                credential
                    .granted_scopes
                    .push(GOOGLE_PROFILE_SCOPE.to_owned());
            }
            let runtime = GoogleTransportRuntime::new_rest(client.clone(), config, credential);
            assert_eq!(
                runtime
                    .execute(&calendar_list_request(), Duration::from_secs(5), 4096, None)
                    .is_ok(),
                calendar_success,
            );
            assert!(runtime.take_avatar_request().is_none());
            assert!(
                !client
                    .calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|call| call.1.contains("lh3.googleusercontent.com"))
            );
        }
    }

    #[derive(Default)]
    struct SyntheticGwsProcess {
        calls: AtomicUsize,
    }

    impl GwsProcessLaunching for SyntheticGwsProcess {
        fn launch(
            &self,
            _executable: &Path,
            _arguments: &[String],
            _timeout: Duration,
            _stdout_limit: usize,
            _stderr_limit: usize,
            _cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<ProcessResult, GwsProcessFailure> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ProcessResult {
                exit_code: 0,
                stdout: br#"{"items":[]}"#.to_vec(),
                stderr: Vec::new(),
            })
        }
    }

    fn calendar_list_request() -> GoogleRequest {
        GoogleRequest::new(GoogleOperation::CalendarList, json!({}), None)
    }

    #[test]
    fn account_preview_denies_an_authorized_calendar_mutation_before_any_http() {
        use crate::google_request::{
            GoogleRequestBuilder, GoogleRequestError, HttpMethod, MutationAuthorization,
        };
        use crate::google_runner::GoogleRunnerError;

        let http = Arc::new(SyntheticRestHttp::default());
        let configuration = GoogleOAuthClientConfiguration::bundled(CLIENT_ID).unwrap();
        let credential = GoogleOAuthCredential::new(
            CLIENT_ID.to_owned(),
            "synthetic-subject".to_owned(),
            "synthetic-refresh".to_owned(),
        );
        let runtime = super::ReadOnlyGoogleExecutor(GoogleTransportRuntime::new_rest(
            http.clone(),
            configuration,
            credential,
        ));
        let deletion = GoogleRequest::authorized(
            GoogleOperation::TaskDelete,
            json!({"tasklist": "fixture-list", "task": "fixture-task"}),
            None,
            MutationAuthorization::ConfirmedDelete,
        );
        assert_eq!(
            GoogleRequestBuilder::build(&deletion).unwrap().method,
            HttpMethod::Delete
        );
        assert!(matches!(
            runtime.execute(&deletion, Duration::from_secs(5), 4096, None),
            Err(GoogleRunnerError::Request(
                GoogleRequestError::ForbiddenOperation
            ))
        ));
        assert!(http.calls.lock().unwrap().is_empty());

        let result = runtime.execute(&calendar_list_request(), Duration::from_secs(5), 4096, None);
        assert!(result.is_ok());
        assert_eq!(http.calls.lock().unwrap().len(), 3);
    }

    #[test]
    fn rest_runtime_refreshes_bound_account_and_executes_calendar_request() {
        let http = Arc::new(SyntheticRestHttp::default());
        let configuration = GoogleOAuthClientConfiguration::bundled(CLIENT_ID).unwrap();
        let credential = GoogleOAuthCredential::new(
            CLIENT_ID.to_owned(),
            "synthetic-subject".to_owned(),
            "synthetic-refresh".to_owned(),
        );
        let runtime = GoogleTransportRuntime::new_rest(http.clone(), configuration, credential);

        let result = GoogleRequestExecutor::execute(
            &runtime,
            &calendar_list_request(),
            Duration::from_secs(5),
            4096,
            None,
        )
        .unwrap();

        assert_eq!(runtime.kind(), GoogleTransportKind::Rest);
        assert_eq!(result.exit_code, 0);
        assert_eq!(
            result.stdout,
            br#"{"items":[{"id":"primary","summary":"Synthetic"}]}"#
        );
        let calls = http.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].0, Some(GoogleOperation::CalendarList));
        assert_eq!(calls[2].2.as_deref(), Some("Bearer synthetic-access"));
    }

    #[test]
    fn gws_runtime_constructs_without_launch_and_executes_through_injected_process() {
        let process = Arc::new(SyntheticGwsProcess::default());
        let process_adapter: Arc<dyn GwsProcessLaunching> = process.clone();
        let executable = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/bin/sh"));
        let executor = GoogleGwsExecutor::with_process(executable, process_adapter);
        let runtime = GoogleTransportRuntime::with_gws_executor(executor);

        assert_eq!(runtime.kind(), GoogleTransportKind::Gws);
        assert_eq!(process.calls.load(Ordering::SeqCst), 0);

        let result = GoogleRequestExecutor::execute(
            &runtime,
            &calendar_list_request(),
            Duration::from_secs(5),
            4096,
            None,
        )
        .unwrap();

        assert_eq!(result.exit_code, 0);
        assert_eq!(result.stdout, br#"{"items":[]}"#);
        assert_eq!(process.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn new_gws_stores_resolved_path_without_starting_a_process() {
        let runtime = GoogleTransportRuntime::new_gws(PathBuf::from("/already/resolved/gws"));

        assert_eq!(runtime.kind(), GoogleTransportKind::Gws);
    }
}
