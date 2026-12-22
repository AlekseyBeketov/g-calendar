//! Bounded process adapter for the optional `gws` Google CLI.
//!
//! Requests are validated by the same closed REST builder used by the direct
//! HTTP transport, then mapped to a fixed CLI operation and an argv vector.
//! No shell parsing or caller-selected host is involved.

use crate::google_request::{
    BuiltGoogleRequest, GoogleOperation, GoogleRequest, GoogleRequestBuilder, GoogleRequestError,
    HttpMethod,
};
use crate::google_runner::{ProcessResult, ReadCancellation};
use crate::google_transport::GwsExecutablePreference;
use serde_json::{Map, Value};
use std::env;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use url::Url;

const MIN_PROCESS_TIMEOUT: Duration = Duration::from_millis(50);
const MAX_PROCESS_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_STDERR_LIMIT: usize = 256 * 1024;
const MAX_STDOUT_LIMIT: usize = 8 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Safe classifications derived from an exit code and bounded stderr. Raw
/// command output is never part of a diagnostic string.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GwsFailureCategory {
    NotFound,
    Quota,
    AuthenticationOrPermission,
    Network,
    CommandFailure,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GwsProcessFailure {
    Unavailable,
    TimedOut,
    OutputTooLarge,
    Cancelled,
    WaitFailed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GoogleGwsError {
    InvalidExecutablePath,
    ExecutableUnavailable,
    InvalidInvocation,
    Request(GoogleRequestError),
    Process {
        operation: GoogleOperation,
        failure: GwsProcessFailure,
        may_have_submitted: bool,
    },
}

impl fmt::Display for GoogleGwsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidExecutablePath => {
                formatter.write_str("gws executable path must be absolute")
            }
            Self::ExecutableUnavailable => {
                formatter.write_str("gws executable is unavailable or not executable")
            }
            Self::InvalidInvocation => {
                formatter.write_str("gws timeout or output limit is invalid")
            }
            Self::Request(error) => fmt::Display::fmt(error, formatter),
            Self::Process {
                operation,
                failure,
                may_have_submitted,
            } => {
                let detail = match failure {
                    GwsProcessFailure::Unavailable => "could not start",
                    GwsProcessFailure::TimedOut => "timed out",
                    GwsProcessFailure::OutputTooLarge => "exceeded the output limit",
                    GwsProcessFailure::Cancelled => "was cancelled",
                    GwsProcessFailure::WaitFailed => "failed while waiting",
                };
                if *may_have_submitted {
                    write!(
                        formatter,
                        "gws {} {detail}; write outcome is unknown",
                        operation.as_str()
                    )
                } else {
                    write!(formatter, "gws {} {detail}", operation.as_str())
                }
            }
        }
    }
}

impl std::error::Error for GoogleGwsError {}

impl From<GoogleRequestError> for GoogleGwsError {
    fn from(error: GoogleRequestError) -> Self {
        Self::Request(error)
    }
}

/// File check used while resolving a configured or documented `gws`
/// executable. It is injectable so path selection tests never launch a real
/// process or depend on the machine's installed programs.
pub trait GwsExecutableChecking: Send + Sync {
    fn is_executable_file(&self, path: &Path) -> bool;
}

/// Uses filesystem metadata and executable permission bits without invoking
/// the candidate.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemGwsExecutableChecker;

impl GwsExecutableChecking for SystemGwsExecutableChecker {
    fn is_executable_file(&self, path: &Path) -> bool {
        is_executable_file(path)
    }
}

/// Resolves only an explicit absolute path or a short documented candidate
/// list. It never searches the inherited `PATH` and never starts the program.
pub struct GwsExecutableResolver {
    home_directory: Option<PathBuf>,
    checker: Arc<dyn GwsExecutableChecking>,
}

impl Default for GwsExecutableResolver {
    fn default() -> Self {
        let home_directory = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute());
        Self::with_checker(home_directory, Arc::new(SystemGwsExecutableChecker))
    }
}

impl GwsExecutableResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_checker(
        home_directory: Option<PathBuf>,
        checker: Arc<dyn GwsExecutableChecking>,
    ) -> Self {
        Self {
            home_directory: home_directory.filter(|home| home.is_absolute()),
            checker,
        }
    }

    /// Returns an executable path for the explicit preference. An invalid or
    /// unavailable configured path is an error; it never falls through to a
    /// different binary. Automatic mode checks only `~/.local/bin/gws`,
    /// `/opt/homebrew/bin/gws`, then `/usr/local/bin/gws`.
    pub fn resolve(&self, preference: &GwsExecutablePreference) -> Result<PathBuf, GoogleGwsError> {
        match preference {
            GwsExecutablePreference::InvalidConfiguredPath => {
                Err(GoogleGwsError::InvalidExecutablePath)
            }
            GwsExecutablePreference::Configured(configured) => {
                if !preference.is_valid() {
                    return Err(GoogleGwsError::InvalidExecutablePath);
                }
                let path = normalize_absolute_path(configured)?;
                if self.checker.is_executable_file(&path) {
                    Ok(path)
                } else {
                    Err(GoogleGwsError::ExecutableUnavailable)
                }
            }
            GwsExecutablePreference::Automatic => self
                .documented_candidates()
                .into_iter()
                .find(|candidate| self.checker.is_executable_file(candidate))
                .ok_or(GoogleGwsError::ExecutableUnavailable),
        }
    }

    fn documented_candidates(&self) -> Vec<PathBuf> {
        let mut candidates = Vec::with_capacity(3);
        if let Some(home) = &self.home_directory {
            candidates.push(home.join(".local/bin/gws"));
        }
        candidates.extend([
            PathBuf::from("/opt/homebrew/bin/gws"),
            PathBuf::from("/usr/local/bin/gws"),
        ]);
        candidates
    }
}

fn normalize_absolute_path(path: &Path) -> Result<PathBuf, GoogleGwsError> {
    if !path.is_absolute() || path.to_string_lossy().contains('\0') {
        return Err(GoogleGwsError::InvalidExecutablePath);
    }

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            std::path::Component::RootDir => normalized.push(component.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                let _ = normalized.pop();
            }
            std::path::Component::Normal(part) => normalized.push(part),
        }
    }
    if normalized.is_absolute() {
        Ok(normalized)
    } else {
        Err(GoogleGwsError::InvalidExecutablePath)
    }
}

/// Narrow process boundary used by the real runner and synthetic fixtures.
/// Implementations must cap captured output and must not invoke a shell.
pub trait GwsProcessLaunching: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    fn launch(
        &self,
        executable: &Path,
        arguments: &[String],
        timeout: Duration,
        stdout_limit: usize,
        stderr_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<ProcessResult, GwsProcessFailure>;
}

/// Runs a validated Google request through one configured `gws` executable.
pub struct GoogleGwsExecutor {
    executable: PathBuf,
    process: Arc<dyn GwsProcessLaunching>,
}

impl GoogleGwsExecutor {
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        Self::with_process(executable, Arc::new(SystemGwsProcessRunner))
    }

    pub fn with_process(
        executable: impl Into<PathBuf>,
        process: Arc<dyn GwsProcessLaunching>,
    ) -> Self {
        Self {
            executable: executable.into(),
            process,
        }
    }

    pub fn execute(
        &self,
        request: &GoogleRequest,
        timeout: Duration,
        output_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<ProcessResult, GoogleGwsError> {
        if !self.executable.is_absolute() {
            return Err(GoogleGwsError::InvalidExecutablePath);
        }
        if output_limit == 0 || timeout.is_zero() {
            return Err(GoogleGwsError::InvalidInvocation);
        }

        let built = GoogleRequestBuilder::build(request)?;
        let operation = request.operation();
        let arguments = command_arguments(operation, &built)?;
        if !is_executable_file(&self.executable) {
            return Err(GoogleGwsError::ExecutableUnavailable);
        }

        let is_read = built.method == HttpMethod::Get;
        if is_read && cancellation.is_some_and(|token| token.check().is_err()) {
            return Err(process_error(
                operation,
                GwsProcessFailure::Cancelled,
                false,
            ));
        }

        let effective_limit = output_limit.min(MAX_STDOUT_LIMIT);
        let effective_timeout = timeout.clamp(MIN_PROCESS_TIMEOUT, MAX_PROCESS_TIMEOUT);
        let result = self
            .process
            .launch(
                &self.executable,
                &arguments,
                effective_timeout,
                effective_limit,
                effective_limit.min(DEFAULT_STDERR_LIMIT),
                is_read.then_some(cancellation).flatten(),
            )
            .map_err(|failure| {
                let may_have_submitted = !is_read
                    && !matches!(
                        failure,
                        GwsProcessFailure::Unavailable | GwsProcessFailure::Cancelled
                    );
                process_error(operation, failure, may_have_submitted)
            })?;

        if result.stdout.len() > effective_limit
            || result.stderr.len() > effective_limit.min(DEFAULT_STDERR_LIMIT)
        {
            return Err(process_error(
                operation,
                GwsProcessFailure::OutputTooLarge,
                !is_read,
            ));
        }
        Ok(result)
    }
}

fn process_error(
    operation: GoogleOperation,
    failure: GwsProcessFailure,
    may_have_submitted: bool,
) -> GoogleGwsError {
    GoogleGwsError::Process {
        operation,
        failure,
        may_have_submitted,
    }
}

/// Returns only a stable category. It never includes the stderr text or any
/// user-controlled identifier that the CLI may have echoed.
pub fn safe_failure_category(result: &ProcessResult) -> Option<GwsFailureCategory> {
    if result.exit_code == 0 {
        return None;
    }

    if let Ok(value) = serde_json::from_slice::<Value>(&result.stderr) {
        let code = value
            .get("error")
            .and_then(|error| error.get("code"))
            .and_then(Value::as_u64);
        if let Some(category) = code.and_then(category_for_status) {
            return Some(category);
        }
    }

    let text = String::from_utf8_lossy(&result.stderr[..result.stderr.len().min(16 * 1024)])
        .to_ascii_lowercase();
    Some(
        if text.contains("404")
            || text.contains("410")
            || text.contains("not found")
            || text.contains("not_found")
        {
            GwsFailureCategory::NotFound
        } else if text.contains("429") || text.contains("quota") || text.contains("rate limit") {
            GwsFailureCategory::Quota
        } else if text.contains("401")
            || text.contains("403")
            || text.contains("unauth")
            || text.contains("permission denied")
        {
            GwsFailureCategory::AuthenticationOrPermission
        } else if text.contains("timeout") || text.contains("timed out") || text.contains("network")
        {
            GwsFailureCategory::Network
        } else {
            GwsFailureCategory::CommandFailure
        },
    )
}

fn category_for_status(status: u64) -> Option<GwsFailureCategory> {
    match status {
        404 | 410 => Some(GwsFailureCategory::NotFound),
        429 => Some(GwsFailureCategory::Quota),
        401 | 403 => Some(GwsFailureCategory::AuthenticationOrPermission),
        _ => None,
    }
}

fn command_arguments(
    operation: GoogleOperation,
    built: &BuiltGoogleRequest,
) -> Result<Vec<String>, GoogleGwsError> {
    let url = Url::parse(&built.url).map_err(|_| GoogleGwsError::InvalidInvocation)?;
    let path: Vec<_> = url
        .path_segments()
        .ok_or(GoogleGwsError::InvalidInvocation)?
        .map(percent_decode_segment)
        .collect::<Result<_, _>>()?;
    let command = command_for(operation);
    let mut params = Map::new();

    for (key, value) in url.query_pairs() {
        if params.contains_key(key.as_ref()) {
            return Err(GoogleGwsError::InvalidInvocation);
        }
        let key = key.into_owned();
        let value = value.into_owned();
        let value = match key.as_str() {
            "maxResults" => Value::from(
                value
                    .parse::<u64>()
                    .map_err(|_| GoogleGwsError::InvalidInvocation)?,
            ),
            "singleEvents" | "showCompleted" | "showHidden" | "showDeleted" => Value::Bool(
                value
                    .parse()
                    .map_err(|_| GoogleGwsError::InvalidInvocation)?,
            ),
            _ => Value::String(value),
        };
        params.insert(key, value);
    }
    insert_resource_path_params(operation, &path, &mut params)?;

    let mut arguments = command
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect::<Vec<_>>();
    if !params.is_empty() {
        arguments.push("--params".to_owned());
        arguments.push(
            serde_json::to_string(&Value::Object(params))
                .map_err(|_| GoogleGwsError::InvalidInvocation)?,
        );
    }
    if let Some(body) = &built.body {
        let value: Value =
            serde_json::from_slice(body).map_err(|_| GoogleGwsError::InvalidInvocation)?;
        arguments.push("--json".to_owned());
        arguments
            .push(serde_json::to_string(&value).map_err(|_| GoogleGwsError::InvalidInvocation)?);
    }
    Ok(arguments)
}

fn command_for(operation: GoogleOperation) -> &'static [&'static str] {
    use GoogleOperation as Op;
    match operation {
        Op::CalendarList => &["calendar", "calendarList", "list"],
        Op::CalendarGet => &["calendar", "calendarList", "get"],
        Op::CalendarInsert => &["calendar", "calendars", "insert"],
        Op::EventsList => &["calendar", "events", "list"],
        Op::EventGet => &["calendar", "events", "get"],
        Op::TaskListsList => &["tasks", "tasklists", "list"],
        Op::TaskListGet => &["tasks", "tasklists", "get"],
        Op::TasksList => &["tasks", "tasks", "list"],
        Op::TaskGet => &["tasks", "tasks", "get"],
        Op::EventInsert => &["calendar", "events", "insert"],
        Op::EventPatch => &["calendar", "events", "patch"],
        Op::EventDelete => &["calendar", "events", "delete"],
        Op::TaskListInsert => &["tasks", "tasklists", "insert"],
        Op::TaskListPatch => &["tasks", "tasklists", "patch"],
        Op::TaskListDelete => &["tasks", "tasklists", "delete"],
        Op::TaskInsert => &["tasks", "tasks", "insert"],
        Op::TaskPatch => &["tasks", "tasks", "patch"],
        Op::TaskMove | Op::TaskReorder => &["tasks", "tasks", "move"],
        Op::TaskDelete => &["tasks", "tasks", "delete"],
    }
}

fn insert_resource_path_params(
    operation: GoogleOperation,
    path: &[String],
    params: &mut Map<String, Value>,
) -> Result<(), GoogleGwsError> {
    use GoogleOperation as Op;
    let resource = match operation {
        Op::CalendarGet => Some(("calendarId", 5)),
        Op::EventsList | Op::EventInsert => Some(("calendarId", 3)),
        Op::EventGet | Op::EventPatch | Op::EventDelete => {
            insert_path_param(path, 3, "calendarId", params)?;
            Some(("eventId", 5))
        }
        Op::TaskListGet | Op::TaskListPatch | Op::TaskListDelete => Some(("tasklist", 5)),
        Op::TasksList | Op::TaskInsert => Some(("tasklist", 3)),
        Op::TaskGet | Op::TaskPatch | Op::TaskMove | Op::TaskReorder | Op::TaskDelete => {
            insert_path_param(path, 3, "tasklist", params)?;
            Some(("task", 5))
        }
        Op::CalendarList | Op::CalendarInsert | Op::TaskListsList | Op::TaskListInsert => None,
    };
    if let Some((name, index)) = resource {
        insert_path_param(path, index, name, params)?;
    }
    Ok(())
}

fn insert_path_param(
    path: &[String],
    index: usize,
    name: &'static str,
    params: &mut Map<String, Value>,
) -> Result<(), GoogleGwsError> {
    let value = path
        .get(index)
        .filter(|value| !value.is_empty())
        .ok_or(GoogleGwsError::InvalidInvocation)?;
    if params
        .insert(name.to_owned(), Value::String(value.clone()))
        .is_some()
    {
        return Err(GoogleGwsError::InvalidInvocation);
    }
    Ok(())
}

fn percent_decode_segment(segment: &str) -> Result<String, GoogleGwsError> {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = bytes.get(index + 1).and_then(|byte| hex_value(*byte));
            let low = bytes.get(index + 2).and_then(|byte| hex_value(*byte));
            let (Some(high), Some(low)) = (high, low) else {
                return Err(GoogleGwsError::InvalidInvocation);
            };
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| GoogleGwsError::InvalidInvocation)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

struct SystemGwsProcessRunner;

impl GwsProcessLaunching for SystemGwsProcessRunner {
    fn launch(
        &self,
        executable: &Path,
        arguments: &[String],
        timeout: Duration,
        stdout_limit: usize,
        stderr_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<ProcessResult, GwsProcessFailure> {
        if !is_executable_file(executable) {
            return Err(GwsProcessFailure::Unavailable);
        }
        let mut command = Command::new(executable);
        command
            .args(arguments)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        extend_path(&mut command);
        let mut child = command
            .spawn()
            .map_err(|_| GwsProcessFailure::Unavailable)?;
        let Some(stdout) = child.stdout.take() else {
            terminate(&mut child);
            let _ = child.wait();
            return Err(GwsProcessFailure::WaitFailed);
        };
        let Some(stderr) = child.stderr.take() else {
            terminate(&mut child);
            let _ = child.wait();
            return Err(GwsProcessFailure::WaitFailed);
        };

        let stdout_bytes = Arc::new(Mutex::new(Vec::new()));
        let stderr_bytes = Arc::new(Mutex::new(Vec::new()));
        let stdout_exceeded = Arc::new(AtomicBool::new(false));
        let stderr_exceeded = Arc::new(AtomicBool::new(false));
        let stdout_thread = spawn_capture(
            stdout,
            Arc::clone(&stdout_bytes),
            Arc::clone(&stdout_exceeded),
            stdout_limit,
        );
        let stderr_thread = spawn_capture(
            stderr,
            Arc::clone(&stderr_bytes),
            Arc::clone(&stderr_exceeded),
            stderr_limit,
        );

        let deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(Instant::now);
        let mut failure = None;
        let status = loop {
            if stdout_exceeded.load(Ordering::Acquire) || stderr_exceeded.load(Ordering::Acquire) {
                failure = Some(GwsProcessFailure::OutputTooLarge);
                terminate(&mut child);
                break child.wait().map_err(|_| GwsProcessFailure::WaitFailed)?;
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(_) => {
                    terminate(&mut child);
                    let _ = child.wait();
                    return Err(GwsProcessFailure::WaitFailed);
                }
            }
            if cancellation.is_some_and(|token| token.check().is_err()) {
                failure = Some(GwsProcessFailure::Cancelled);
                terminate(&mut child);
                break child.wait().map_err(|_| GwsProcessFailure::WaitFailed)?;
            }
            if Instant::now() >= deadline {
                failure = Some(GwsProcessFailure::TimedOut);
                terminate(&mut child);
                break child.wait().map_err(|_| GwsProcessFailure::WaitFailed)?;
            }
            thread::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
        };

        if stdout_thread.join().is_err() || stderr_thread.join().is_err() {
            return Err(GwsProcessFailure::WaitFailed);
        }
        if let Some(failure) = failure {
            return Err(failure);
        }
        Ok(ProcessResult {
            exit_code: status.code().unwrap_or(-1),
            stdout: clone_capture(&stdout_bytes),
            stderr: clone_capture(&stderr_bytes),
        })
    }
}

fn spawn_capture<R: Read + Send + 'static>(
    mut reader: R,
    target: Arc<Mutex<Vec<u8>>>,
    exceeded: Arc<AtomicBool>,
    limit: usize,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut chunk = [0; 16 * 1024];
        loop {
            let read = match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            let mut output = target
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let remaining = limit.saturating_sub(output.len());
            if read > remaining {
                output.extend_from_slice(&chunk[..remaining]);
                exceeded.store(true, Ordering::Release);
            } else {
                output.extend_from_slice(&chunk[..read]);
            }
        }
    })
}

fn clone_capture(capture: &Mutex<Vec<u8>>) -> Vec<u8> {
    capture
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn terminate(child: &mut Child) {
    let _ = child.kill();
}

fn is_executable_file(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn extend_path(command: &mut Command) {
    let mut paths: Vec<PathBuf> = env::var_os("PATH")
        .map(|path| env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        paths.push(home.join(".local/bin"));
    }
    paths.extend([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ]);
    let mut unique = Vec::new();
    for path in paths {
        if !path.as_os_str().is_empty() && !unique.contains(&path) {
            unique.push(path);
        }
    }
    if let Ok(path) = env::join_paths(unique) {
        command.env("PATH", path);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GoogleGwsError, GoogleGwsExecutor, GwsFailureCategory, GwsProcessFailure,
        GwsProcessLaunching, command_arguments, safe_failure_category,
    };
    use crate::google_request::{GoogleOperation, GoogleRequest, MutationAuthorization};
    use crate::google_runner::{CancellationError, ProcessResult, ReadCancellation};
    use serde_json::{Value, json};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    struct FakeProcess {
        result: Mutex<Option<Result<ProcessResult, GwsProcessFailure>>>,
        arguments: Mutex<Vec<String>>,
        stdout_limit: Mutex<usize>,
        stderr_limit: Mutex<usize>,
        timeout: Mutex<Duration>,
        launched: Mutex<bool>,
    }

    impl FakeProcess {
        fn returning(result: Result<ProcessResult, GwsProcessFailure>) -> Self {
            Self {
                result: Mutex::new(Some(result)),
                arguments: Mutex::new(Vec::new()),
                stdout_limit: Mutex::new(0),
                stderr_limit: Mutex::new(0),
                timeout: Mutex::new(Duration::ZERO),
                launched: Mutex::new(false),
            }
        }
    }

    impl GwsProcessLaunching for FakeProcess {
        fn launch(
            &self,
            _executable: &Path,
            arguments: &[String],
            timeout: Duration,
            stdout_limit: usize,
            stderr_limit: usize,
            _cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<ProcessResult, GwsProcessFailure> {
            *self.arguments.lock().unwrap() = arguments.to_vec();
            *self.stdout_limit.lock().unwrap() = stdout_limit;
            *self.stderr_limit.lock().unwrap() = stderr_limit;
            *self.timeout.lock().unwrap() = timeout;
            *self.launched.lock().unwrap() = true;
            self.result.lock().unwrap().take().unwrap()
        }
    }

    fn executor(process: Arc<FakeProcess>) -> GoogleGwsExecutor {
        GoogleGwsExecutor::with_process(PathBuf::from("/bin/sh"), process)
    }

    fn success() -> ProcessResult {
        ProcessResult {
            exit_code: 0,
            stdout: br#"{"items":[]}"#.to_vec(),
            stderr: Vec::new(),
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

    #[test]
    fn read_uses_fixed_gws_command_and_separate_argv_for_json_params() {
        let process = Arc::new(FakeProcess::returning(Ok(success())));
        let request = GoogleRequest::new(
            GoogleOperation::CalendarList,
            json!({"maxResults":250,"pageToken":"next token/+"}),
            None,
        );
        executor(Arc::clone(&process))
            .execute(&request, Duration::from_secs(5), 1024, None)
            .unwrap();

        assert_eq!(
            *process.arguments.lock().unwrap(),
            [
                "calendar",
                "calendarList",
                "list",
                "--params",
                r#"{"maxResults":250,"pageToken":"next token/+"}"#
            ]
        );
        assert_eq!(*process.stdout_limit.lock().unwrap(), 1024);
        assert_eq!(*process.stderr_limit.lock().unwrap(), 1024);
        assert_eq!(*process.timeout.lock().unwrap(), Duration::from_secs(5));
    }

    #[test]
    fn mutation_preserves_body_and_path_identity_as_distinct_argv_items() {
        let request = GoogleRequest::authorized(
            GoogleOperation::EventInsert,
            json!({"calendarId":"calendar/id","sendUpdates":"none"}),
            Some(json!({"summary":"Synthetic meeting"})),
            MutationAuthorization::UserSave,
        );
        let built = crate::google_request::GoogleRequestBuilder::build(&request).unwrap();
        let args = command_arguments(GoogleOperation::EventInsert, &built).unwrap();
        assert_eq!(&args[..3], ["calendar", "events", "insert"]);
        assert_eq!(args[3], "--params");
        assert_eq!(
            serde_json::from_str::<Value>(&args[4]).unwrap(),
            json!({"calendarId":"calendar/id","sendUpdates":"none"})
        );
        assert_eq!(args[5], "--json");
        assert_eq!(
            serde_json::from_str::<Value>(&args[6]).unwrap(),
            json!({"summary":"Synthetic meeting"})
        );
        assert!(args.iter().all(|arg| !arg.contains("https://")));
    }

    #[test]
    fn path_and_query_parameters_keep_google_gws_types() {
        let request = GoogleRequest::new(
            GoogleOperation::EventsList,
            json!({
                "calendarId":"work/id",
                "timeMin":"2026-01-01T00:00:00Z",
                "timeMax":"2026-01-02T00:00:00Z",
                "timeZone":"Europe/Moscow",
                "singleEvents":true,
                "orderBy":"startTime",
                "maxResults":250
            }),
            None,
        );
        let built = crate::google_request::GoogleRequestBuilder::build(&request).unwrap();
        let args = command_arguments(GoogleOperation::EventsList, &built).unwrap();
        let params: Value = serde_json::from_str(&args[4]).unwrap();
        assert_eq!(params["calendarId"], "work/id");
        assert_eq!(params["singleEvents"], true);
        assert_eq!(params["maxResults"], 250);
    }

    #[test]
    fn task_move_and_reorder_share_the_fixed_move_command_and_keep_parent_ids() {
        let move_request = GoogleRequest::authorized(
            GoogleOperation::TaskMove,
            json!({
                "tasklist":"source/list",
                "task":"task/one",
                "destinationTasklist":"destination/list"
            }),
            None,
            MutationAuthorization::UserSave,
        );
        let move_built = crate::google_request::GoogleRequestBuilder::build(&move_request).unwrap();
        let move_args = command_arguments(GoogleOperation::TaskMove, &move_built).unwrap();
        assert_eq!(&move_args[..3], ["tasks", "tasks", "move"]);
        let move_params: Value = serde_json::from_str(&move_args[4]).unwrap();
        assert_eq!(move_params["tasklist"], "source/list");
        assert_eq!(move_params["task"], "task/one");
        assert_eq!(move_params["destinationTasklist"], "destination/list");

        let reorder_request = GoogleRequest::authorized(
            GoogleOperation::TaskReorder,
            json!({
                "tasklist":"list-1",
                "task":"task-2",
                "parent":"parent-1",
                "previous":"task-1"
            }),
            None,
            MutationAuthorization::UserSave,
        );
        let reorder_built =
            crate::google_request::GoogleRequestBuilder::build(&reorder_request).unwrap();
        let reorder_args = command_arguments(GoogleOperation::TaskReorder, &reorder_built).unwrap();
        assert_eq!(&reorder_args[..3], ["tasks", "tasks", "move"]);
        let reorder_params: Value = serde_json::from_str(&reorder_args[4]).unwrap();
        assert_eq!(reorder_params["parent"], "parent-1");
        assert_eq!(reorder_params["previous"], "task-1");
    }

    #[test]
    fn invalid_authorization_is_rejected_before_starting_process() {
        let process = Arc::new(FakeProcess::returning(Ok(success())));
        let request = GoogleRequest::new(
            GoogleOperation::EventDelete,
            json!({"calendarId":"c","eventId":"e"}),
            None,
        );
        assert!(matches!(
            executor(Arc::clone(&process)).execute(&request, Duration::from_secs(5), 1024, None),
            Err(GoogleGwsError::Request(_))
        ));
        assert!(!*process.launched.lock().unwrap());
    }

    #[test]
    fn cancelled_read_is_never_launched_and_writes_ignore_read_cancellation() {
        let read_process = Arc::new(FakeProcess::returning(Ok(success())));
        let read = GoogleRequest::new(GoogleOperation::CalendarList, json!({}), None);
        assert!(matches!(
            executor(Arc::clone(&read_process)).execute(
                &read,
                Duration::from_secs(5),
                1024,
                Some(&Cancelled)
            ),
            Err(GoogleGwsError::Process {
                failure: GwsProcessFailure::Cancelled,
                may_have_submitted: false,
                ..
            })
        ));
        assert!(!*read_process.launched.lock().unwrap());

        let write_process = Arc::new(FakeProcess::returning(Ok(success())));
        let write = GoogleRequest::authorized(
            GoogleOperation::TaskListInsert,
            json!({}),
            Some(json!({"title":"Synthetic"})),
            MutationAuthorization::UserSave,
        );
        executor(Arc::clone(&write_process))
            .execute(&write, Duration::from_secs(5), 1024, Some(&Cancelled))
            .unwrap();
        assert!(*write_process.launched.lock().unwrap());
    }

    #[test]
    fn limits_timeout_and_captured_output_are_enforced() {
        let process = Arc::new(FakeProcess::returning(Ok(success())));
        executor(Arc::clone(&process))
            .execute(
                &GoogleRequest::new(GoogleOperation::CalendarList, json!({}), None),
                Duration::from_secs(500),
                usize::MAX,
                None,
            )
            .unwrap();
        assert_eq!(*process.timeout.lock().unwrap(), Duration::from_secs(120));
        assert_eq!(*process.stdout_limit.lock().unwrap(), 8 * 1024 * 1024);
        assert_eq!(*process.stderr_limit.lock().unwrap(), 256 * 1024);

        let mut oversized = success();
        oversized.stdout = vec![b'x'; 17];
        assert!(matches!(
            executor(Arc::new(FakeProcess::returning(Ok(oversized)))).execute(
                &GoogleRequest::authorized(
                    GoogleOperation::TaskListInsert,
                    json!({}),
                    Some(json!({"title":"Synthetic"})),
                    MutationAuthorization::UserSave,
                ),
                Duration::from_secs(5),
                16,
                None
            ),
            Err(GoogleGwsError::Process {
                failure: GwsProcessFailure::OutputTooLarge,
                may_have_submitted: true,
                ..
            })
        ));
    }

    #[test]
    fn safe_failure_categories_never_include_stderr_payload() {
        let result = ProcessResult {
            exit_code: 3,
            stdout: Vec::new(),
            stderr: br#"{"error":{"code":404,"message":"private event id"}}"#.to_vec(),
        };
        assert_eq!(
            safe_failure_category(&result),
            Some(GwsFailureCategory::NotFound)
        );
        let category = safe_failure_category(&ProcessResult {
            exit_code: 1,
            stdout: Vec::new(),
            stderr: b"quota: private-calendar-name".to_vec(),
        });
        assert_eq!(category, Some(GwsFailureCategory::Quota));
        assert!(!format!("{category:?}").contains("private-calendar-name"));
        assert_eq!(safe_failure_category(&success()), None);
    }

    #[test]
    fn write_timeout_diagnostic_explicitly_marks_uncertain_submission() {
        let error = GoogleGwsError::Process {
            operation: GoogleOperation::TaskPatch,
            failure: GwsProcessFailure::TimedOut,
            may_have_submitted: true,
        };
        assert!(error.to_string().contains("outcome is unknown"));
        assert!(!error.to_string().contains("stderr"));
    }
}

#[cfg(test)]
mod executable_resolver_tests {
    use super::{GoogleGwsError, GwsExecutableChecking, GwsExecutableResolver};
    use crate::google_transport::GwsExecutablePreference;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct FakeExecutableChecker {
        executables: HashSet<PathBuf>,
        checked: Mutex<Vec<PathBuf>>,
    }

    impl FakeExecutableChecker {
        fn with_executables(paths: impl IntoIterator<Item = PathBuf>) -> Self {
            Self {
                executables: paths.into_iter().collect(),
                checked: Mutex::new(Vec::new()),
            }
        }

        fn checked(&self) -> Vec<PathBuf> {
            self.checked.lock().unwrap().clone()
        }
    }

    impl GwsExecutableChecking for FakeExecutableChecker {
        fn is_executable_file(&self, path: &Path) -> bool {
            self.checked.lock().unwrap().push(path.to_path_buf());
            self.executables.contains(path)
        }
    }

    #[test]
    fn automatic_resolution_checks_only_documented_candidates_in_order() {
        let home_gws = PathBuf::from("/Users/test/.local/bin/gws");
        let homebrew_gws = PathBuf::from("/opt/homebrew/bin/gws");
        let checker = Arc::new(FakeExecutableChecker::with_executables([
            homebrew_gws.clone()
        ]));
        let resolver = GwsExecutableResolver::with_checker(
            Some(PathBuf::from("/Users/test")),
            checker.clone(),
        );

        assert_eq!(
            resolver.resolve(&GwsExecutablePreference::Automatic),
            Ok(homebrew_gws.clone())
        );
        assert_eq!(checker.checked(), [home_gws, homebrew_gws]);
    }

    #[test]
    fn invalid_explicit_preference_does_not_try_automatic_candidates() {
        let checker = Arc::new(FakeExecutableChecker::with_executables([PathBuf::from(
            "/Users/test/.local/bin/gws",
        )]));
        let resolver = GwsExecutableResolver::with_checker(
            Some(PathBuf::from("/Users/test")),
            checker.clone(),
        );

        assert_eq!(
            resolver.resolve(&GwsExecutablePreference::InvalidConfiguredPath),
            Err(GoogleGwsError::InvalidExecutablePath)
        );
        assert!(checker.checked().is_empty());
    }

    #[test]
    fn unavailable_explicit_path_does_not_fall_back_to_an_installed_candidate() {
        let candidate = PathBuf::from("/Users/test/.local/bin/gws");
        let checker = Arc::new(FakeExecutableChecker::with_executables([candidate]));
        let resolver = GwsExecutableResolver::with_checker(
            Some(PathBuf::from("/Users/test")),
            checker.clone(),
        );

        assert_eq!(
            resolver.resolve(&GwsExecutablePreference::Configured(PathBuf::from(
                "/custom/bin/gws",
            ))),
            Err(GoogleGwsError::ExecutableUnavailable)
        );
        assert_eq!(checker.checked(), [PathBuf::from("/custom/bin/gws")]);
    }

    #[test]
    fn configured_absolute_path_is_normalized_before_validation() {
        let normalized = PathBuf::from("/custom/gws");
        let checker = Arc::new(FakeExecutableChecker::with_executables(
            [normalized.clone()],
        ));
        let resolver = GwsExecutableResolver::with_checker(None, checker.clone());

        assert_eq!(
            resolver.resolve(&GwsExecutablePreference::Configured(PathBuf::from(
                "/custom/bin/../gws",
            ))),
            Ok(normalized.clone())
        );
        assert_eq!(checker.checked(), [normalized]);
    }

    #[test]
    fn automatic_resolution_reports_unavailable_without_path_search() {
        let checker = Arc::new(FakeExecutableChecker::default());
        let resolver = GwsExecutableResolver::with_checker(None, checker.clone());

        assert_eq!(
            resolver.resolve(&GwsExecutablePreference::Automatic),
            Err(GoogleGwsError::ExecutableUnavailable)
        );
        assert_eq!(
            checker.checked(),
            [
                PathBuf::from("/opt/homebrew/bin/gws"),
                PathBuf::from("/usr/local/bin/gws"),
            ]
        );
    }
}
