//! Adapter between the bounded `gws` process executor and shared Google
//! read/mutation services.
//!
//! This layer never retries requests. In particular, a write whose process
//! may have submitted it remains an unknown mutation outcome.

use crate::google_gws::{GoogleGwsError, GoogleGwsExecutor, GwsProcessFailure};
use crate::google_request::{GoogleOperation, GoogleRequest};
use crate::google_runner::{
    GoogleRunnerError, HttpFailure, ProcessResult, ReadCancellation, UnknownOutcomeReason,
    UnsubmittedReason,
};
use crate::google_service::GoogleRequestExecutor;
use std::time::Duration;

impl GoogleRequestExecutor for GoogleGwsExecutor {
    fn execute(
        &self,
        request: &GoogleRequest,
        timeout: Duration,
        output_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<ProcessResult, GoogleRunnerError> {
        let is_read = is_read_operation(request.operation());
        GoogleGwsExecutor::execute(self, request, timeout, output_limit, cancellation)
            .map_err(|error| map_gws_error(error, is_read))
    }
}

fn is_read_operation(operation: GoogleOperation) -> bool {
    // Keep this list aligned with the GET routes in GoogleRequestBuilder.
    matches!(
        operation,
        GoogleOperation::CalendarList
            | GoogleOperation::CalendarGet
            | GoogleOperation::EventsList
            | GoogleOperation::EventGet
            | GoogleOperation::TaskListsList
            | GoogleOperation::TaskListGet
            | GoogleOperation::TasksList
            | GoogleOperation::TaskGet
    )
}

fn map_gws_error(error: GoogleGwsError, is_read: bool) -> GoogleRunnerError {
    match error {
        GoogleGwsError::InvalidExecutablePath if is_read => GoogleRunnerError::InvalidInvocation,
        GoogleGwsError::InvalidExecutablePath => {
            GoogleRunnerError::MutationUnsubmitted(UnsubmittedReason::ExecutorUnavailable)
        }
        GoogleGwsError::InvalidInvocation => GoogleRunnerError::InvalidInvocation,
        GoogleGwsError::ExecutableUnavailable if is_read => {
            GoogleRunnerError::Http(HttpFailure::Network)
        }
        GoogleGwsError::ExecutableUnavailable => {
            GoogleRunnerError::MutationUnsubmitted(UnsubmittedReason::ExecutorUnavailable)
        }
        GoogleGwsError::Request(error) => GoogleRunnerError::Request(error),
        GoogleGwsError::Process {
            failure,
            may_have_submitted: true,
            ..
        } => GoogleRunnerError::MutationOutcomeUnknown(map_unknown_outcome(failure)),
        GoogleGwsError::Process {
            failure,
            may_have_submitted: false,
            ..
        } if is_read => map_read_failure(failure),
        GoogleGwsError::Process {
            failure,
            may_have_submitted: false,
            ..
        } => map_unsubmitted_write_failure(failure),
    }
}

fn map_read_failure(failure: GwsProcessFailure) -> GoogleRunnerError {
    match failure {
        GwsProcessFailure::Unavailable | GwsProcessFailure::WaitFailed => {
            GoogleRunnerError::Http(HttpFailure::Network)
        }
        GwsProcessFailure::TimedOut => GoogleRunnerError::DeadlineExceeded,
        GwsProcessFailure::OutputTooLarge => GoogleRunnerError::ResponseTooLarge,
        GwsProcessFailure::Cancelled => GoogleRunnerError::ReadCancelled,
    }
}

fn map_unsubmitted_write_failure(failure: GwsProcessFailure) -> GoogleRunnerError {
    match failure {
        GwsProcessFailure::Unavailable => {
            GoogleRunnerError::MutationUnsubmitted(UnsubmittedReason::ExecutorUnavailable)
        }
        GwsProcessFailure::Cancelled => {
            GoogleRunnerError::MutationUnsubmitted(UnsubmittedReason::Cancelled)
        }
        GwsProcessFailure::TimedOut => {
            GoogleRunnerError::MutationUnsubmitted(UnsubmittedReason::DeadlineExceeded)
        }
        // These failures are not produced with `may_have_submitted == false`
        // by the system GWS runner. Keep their typed transport meaning if an
        // alternate process adapter can prove the write was not submitted.
        GwsProcessFailure::OutputTooLarge => GoogleRunnerError::Http(HttpFailure::OutputTooLarge),
        GwsProcessFailure::WaitFailed => GoogleRunnerError::Http(HttpFailure::Network),
    }
}

fn map_unknown_outcome(failure: GwsProcessFailure) -> UnknownOutcomeReason {
    match failure {
        GwsProcessFailure::TimedOut => UnknownOutcomeReason::DeadlineExceeded,
        GwsProcessFailure::OutputTooLarge => UnknownOutcomeReason::ResponseTooLarge,
        GwsProcessFailure::Unavailable | GwsProcessFailure::WaitFailed => {
            UnknownOutcomeReason::Transport(HttpFailure::Network)
        }
        GwsProcessFailure::Cancelled => UnknownOutcomeReason::Transport(HttpFailure::Cancelled),
    }
}

#[cfg(test)]
mod tests {
    use super::GoogleRequestExecutor;
    use crate::google_gws::{GoogleGwsExecutor, GwsProcessFailure, GwsProcessLaunching};
    use crate::google_request::{GoogleOperation, GoogleRequest, MutationAuthorization};
    use crate::google_runner::{
        CancellationError, GoogleRunnerError, HttpFailure, ProcessResult, ReadCancellation,
        UnknownOutcomeReason, UnsubmittedReason,
    };
    use serde_json::json;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    struct FakeProcess {
        result: Mutex<Option<Result<ProcessResult, GwsProcessFailure>>>,
        calls: AtomicUsize,
    }

    impl FakeProcess {
        fn returning(result: Result<ProcessResult, GwsProcessFailure>) -> Self {
            Self {
                result: Mutex::new(Some(result)),
                calls: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl GwsProcessLaunching for FakeProcess {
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
            self.result.lock().unwrap().take().unwrap()
        }
    }

    #[derive(Debug)]
    struct Cancelled;

    impl ReadCancellation for Cancelled {
        fn check(&self) -> Result<(), CancellationError> {
            Err(CancellationError)
        }

        fn wait_for_retry(&self, _duration: Duration) -> Result<(), CancellationError> {
            Err(CancellationError)
        }
    }

    fn executor(
        result: Result<ProcessResult, GwsProcessFailure>,
    ) -> (GoogleGwsExecutor, Arc<FakeProcess>) {
        let process = Arc::new(FakeProcess::returning(result));
        let process_adapter: Arc<dyn GwsProcessLaunching> = process.clone();
        let executor = GoogleGwsExecutor::with_process(PathBuf::from("/bin/sh"), process_adapter);
        (executor, process)
    }

    fn read_request() -> GoogleRequest {
        GoogleRequest::new(GoogleOperation::CalendarList, json!({}), None)
    }

    fn write_request() -> GoogleRequest {
        GoogleRequest::authorized(
            GoogleOperation::EventInsert,
            json!({"calendarId":"calendar-1", "sendUpdates":"none"}),
            Some(json!({"summary":"Synthetic event"})),
            MutationAuthorization::UserSave,
        )
    }

    fn run(
        executor: &GoogleGwsExecutor,
        request: &GoogleRequest,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<ProcessResult, GoogleRunnerError> {
        GoogleRequestExecutor::execute(
            executor,
            request,
            Duration::from_secs(5),
            1024,
            cancellation,
        )
    }

    #[test]
    fn successful_process_result_is_preserved() {
        let expected = ProcessResult {
            exit_code: 0,
            stdout: br#"{"items":[]}"#.to_vec(),
            stderr: Vec::new(),
        };
        let (executor, process) = executor(Ok(expected.clone()));

        assert_eq!(run(&executor, &read_request(), None), Ok(expected));
        assert_eq!(process.calls(), 1);
    }

    #[test]
    fn unavailable_executable_is_unsubmitted_for_write_without_launching() {
        let process = Arc::new(FakeProcess::returning(Ok(ProcessResult {
            exit_code: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })));
        let process_adapter: Arc<dyn GwsProcessLaunching> = process.clone();
        let executor = GoogleGwsExecutor::with_process(
            PathBuf::from("/definitely-not-a-gws-executable"),
            process_adapter,
        );

        assert_eq!(
            run(&executor, &write_request(), None),
            Err(GoogleRunnerError::MutationUnsubmitted(
                UnsubmittedReason::ExecutorUnavailable
            ))
        );
        assert_eq!(process.calls(), 0);
    }

    #[test]
    fn invalid_executable_path_is_unsubmitted_for_write_without_launching() {
        let process = Arc::new(FakeProcess::returning(Ok(ProcessResult {
            exit_code: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })));
        let process_adapter: Arc<dyn GwsProcessLaunching> = process.clone();
        let executor = GoogleGwsExecutor::with_process(PathBuf::from("gws"), process_adapter);

        assert_eq!(
            run(&executor, &write_request(), None),
            Err(GoogleRunnerError::MutationUnsubmitted(
                UnsubmittedReason::ExecutorUnavailable
            ))
        );
        assert_eq!(process.calls(), 0);
    }

    #[test]
    fn process_unavailable_is_unsubmitted_for_write() {
        let (executor, process) = executor(Err(GwsProcessFailure::Unavailable));

        assert_eq!(
            run(&executor, &write_request(), None),
            Err(GoogleRunnerError::MutationUnsubmitted(
                UnsubmittedReason::ExecutorUnavailable
            ))
        );
        assert_eq!(process.calls(), 1);
    }

    #[test]
    fn read_process_failures_map_to_stable_runner_errors() {
        let cases = [
            (
                GwsProcessFailure::Cancelled,
                GoogleRunnerError::ReadCancelled,
            ),
            (
                GwsProcessFailure::TimedOut,
                GoogleRunnerError::DeadlineExceeded,
            ),
            (
                GwsProcessFailure::OutputTooLarge,
                GoogleRunnerError::ResponseTooLarge,
            ),
            (
                GwsProcessFailure::Unavailable,
                GoogleRunnerError::Http(HttpFailure::Network),
            ),
            (
                GwsProcessFailure::WaitFailed,
                GoogleRunnerError::Http(HttpFailure::Network),
            ),
        ];

        for (failure, expected) in cases {
            let (executor, process) = executor(Err(failure));
            assert_eq!(run(&executor, &read_request(), None), Err(expected));
            assert_eq!(process.calls(), 1);
        }
    }

    #[test]
    fn cancelled_read_is_not_started() {
        let (executor, process) = executor(Ok(ProcessResult {
            exit_code: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }));

        assert_eq!(
            run(&executor, &read_request(), Some(&Cancelled)),
            Err(GoogleRunnerError::ReadCancelled)
        );
        assert_eq!(process.calls(), 0);
    }

    #[test]
    fn possibly_submitted_writes_are_unknown_and_never_retried() {
        let cases = [
            (
                GwsProcessFailure::TimedOut,
                UnknownOutcomeReason::DeadlineExceeded,
            ),
            (
                GwsProcessFailure::OutputTooLarge,
                UnknownOutcomeReason::ResponseTooLarge,
            ),
            (
                GwsProcessFailure::WaitFailed,
                UnknownOutcomeReason::Transport(HttpFailure::Network),
            ),
        ];

        for (failure, reason) in cases {
            let (executor, process) = executor(Err(failure));
            assert_eq!(
                run(&executor, &write_request(), None),
                Err(GoogleRunnerError::MutationOutcomeUnknown(reason))
            );
            assert_eq!(process.calls(), 1);
        }
    }

    #[test]
    fn may_have_submitted_always_maps_to_unknown_outcome() {
        use super::map_gws_error;
        use crate::google_gws::GoogleGwsError;

        for failure in [
            GwsProcessFailure::Unavailable,
            GwsProcessFailure::TimedOut,
            GwsProcessFailure::OutputTooLarge,
            GwsProcessFailure::Cancelled,
            GwsProcessFailure::WaitFailed,
        ] {
            let error = GoogleGwsError::Process {
                operation: GoogleOperation::EventInsert,
                failure,
                may_have_submitted: true,
            };
            assert!(matches!(
                map_gws_error(error, false),
                GoogleRunnerError::MutationOutcomeUnknown(_)
            ));
        }
    }

    #[test]
    fn request_validation_errors_are_preserved_before_process_launch() {
        let (executor, process) = executor(Ok(ProcessResult {
            exit_code: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }));
        let invalid_write = GoogleRequest::new(
            GoogleOperation::EventDelete,
            json!({"calendarId":"calendar-1","eventId":"event-1"}),
            None,
        );

        assert!(matches!(
            run(&executor, &invalid_write, None),
            Err(GoogleRunnerError::Request(_))
        ));
        assert_eq!(process.calls(), 0);
    }
}
