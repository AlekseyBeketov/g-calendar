//! Opt-in local diagnostics with a closed, privacy-safe event schema.
//!
//! The logger accepts only fixed event/outcome/Google-operation values,
//! typed OAuth failure details, and a duration. It has no API for calendar contents, task titles, identifiers,
//! credentials, or arbitrary payloads.

use crate::google_request::GoogleOperation;
use serde_json::{Map, Number, Value};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_PENDING_RECORDS: usize = 256;
const MAX_PENDING_CONTROLS: usize = 16;
const MIN_FILE_LIMIT: usize = 256;
const DEFAULT_FILE_LIMIT: usize = 256 * 1024;
const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_FILES: usize = 14;

/// A fixed diagnostic event. No free-form fields are accepted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticEvent {
    Launch,
    RequestStarted,
    RequestFinished,
    OAuthFailed,
    KeychainFailed,
    MutationStarted,
    MutationFinished,
    UiStall,
    UiRecovered,
}

impl DiagnosticEvent {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Launch => "launch",
            Self::RequestStarted => "requestStarted",
            Self::RequestFinished => "requestFinished",
            Self::OAuthFailed => "oauthFailed",
            Self::KeychainFailed => "keychainFailed",
            Self::MutationStarted => "mutationStarted",
            Self::MutationFinished => "mutationFinished",
            Self::UiStall => "uiStall",
            Self::UiRecovered => "uiRecovered",
        }
    }
}

/// A fixed diagnostic outcome. Error text is deliberately excluded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticOutcome {
    Success,
    Failure,
    Timeout,
    Cancelled,
    PendingVerification,
    Rejected,
    InvalidResponse,
}

impl DiagnosticOutcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::PendingVerification => "pendingVerification",
            Self::Rejected => "rejected",
            Self::InvalidResponse => "invalidResponse",
        }
    }
}

/// The OAuth boundary that failed. Values never contain endpoints or account data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OAuthDiagnosticStage {
    Token,
    UserInfo,
}

impl OAuthDiagnosticStage {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Token => "token",
            Self::UserInfo => "userInfo",
        }
    }
}

/// A closed allowlist of OAuth and local failure categories. Arbitrary
/// provider error descriptions and response bodies cannot enter the logger.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OAuthDiagnosticReason {
    Network,
    Redirected,
    Timeout,
    ResponseTooLarge,
    Cancelled,
    HttpError,
    InvalidGrant,
    InvalidClient,
    InvalidRequest,
    InvalidToken,
    UnauthorizedClient,
    TemporarilyUnavailable,
    ServerError,
    InvalidResponse,
    MissingAccessToken,
    MissingRefreshToken,
    InvalidCredential,
    SubjectMismatch,
}

impl OAuthDiagnosticReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Redirected => "redirected",
            Self::Timeout => "timeout",
            Self::ResponseTooLarge => "responseTooLarge",
            Self::Cancelled => "cancelled",
            Self::HttpError => "httpError",
            Self::InvalidGrant => "invalid_grant",
            Self::InvalidClient => "invalid_client",
            Self::InvalidRequest => "invalid_request",
            Self::InvalidToken => "invalid_token",
            Self::UnauthorizedClient => "unauthorized_client",
            Self::TemporarilyUnavailable => "temporarily_unavailable",
            Self::ServerError => "server_error",
            Self::InvalidResponse => "invalidResponse",
            Self::MissingAccessToken => "missingAccessToken",
            Self::MissingRefreshToken => "missingRefreshToken",
            Self::InvalidCredential => "invalidCredential",
            Self::SubjectMismatch => "subjectMismatch",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OAuthDiagnosticFailure {
    pub stage: OAuthDiagnosticStage,
    pub status: Option<u16>,
    pub reason: OAuthDiagnosticReason,
}

/// A fixed Keychain operation phase; never store the item or service name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeychainDiagnosticStage {
    OpenUserKeychain,
    Read,
    ReadBeforeWrite,
    AddOrUpdate,
    Delete,
}

impl KeychainDiagnosticStage {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::OpenUserKeychain => "openUserKeychain",
            Self::Read => "read",
            Self::ReadBeforeWrite => "readBeforeWrite",
            Self::AddOrUpdate => "addOrUpdate",
            Self::Delete => "delete",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeychainItemKind {
    Configuration,
    Credential,
    ArchivedProfile,
    Other,
}

impl KeychainItemKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Configuration => "configuration",
            Self::Credential => "credential",
            Self::ArchivedProfile => "archivedProfile",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeychainDiagnosticFailure {
    pub stage: KeychainDiagnosticStage,
    pub item: KeychainItemKind,
    pub status: i32,
}

/// Injectable time source for deterministic retention and rotation tests.
pub trait DiagnosticsClock: Send + Sync + 'static {
    fn now(&self) -> SystemTime;
}

/// Wall-clock time source used by the product logger.
#[derive(Default)]
pub struct SystemDiagnosticsClock;

impl DiagnosticsClock for SystemDiagnosticsClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Errors while scheduling asynchronous maintenance work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticsError {
    QueueFull,
    Closed,
}

#[derive(Clone, Copy)]
struct LoggerState {
    enabled: bool,
    generation: u64,
}

struct Shared {
    state: Mutex<LoggerState>,
    queue: Mutex<QueueState>,
    ready: Condvar,
    directory: PathBuf,
    file_limit: usize,
    clock: Arc<dyn DiagnosticsClock>,
}

struct QueueState {
    commands: VecDeque<Command>,
    pending_records: usize,
    pending_controls: usize,
    closed: bool,
}

enum Command {
    Record(QueuedRecord),
    Prune(SystemTime),
    Clear(mpsc::SyncSender<io::Result<()>>),
    Barrier(mpsc::SyncSender<()>),
    #[cfg(test)]
    Hold(mpsc::Receiver<()>),
}

struct QueuedRecord {
    generation: u64,
    time: SystemTime,
    event: DiagnosticEvent,
    operation: Option<GoogleOperation>,
    outcome: Option<DiagnosticOutcome>,
    duration_ms: Option<i64>,
    oauth_failure: Option<OAuthDiagnosticFailure>,
    keychain_failure: Option<KeychainDiagnosticFailure>,
}

/// Bounded, asynchronous local diagnostics writer.
pub struct DiagnosticsLogger {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl DiagnosticsLogger {
    /// Starts a logger with the product defaults.
    pub fn new(directory: impl Into<PathBuf>, enabled: bool) -> io::Result<Self> {
        Self::with_clock_and_limit(
            directory,
            enabled,
            DEFAULT_FILE_LIMIT,
            Arc::new(SystemDiagnosticsClock),
        )
    }

    /// Creates the product logger in the Rust macOS Application Support
    /// location: `~/Library/Application Support/g-calendar-rust/Logs`.
    pub fn application_default(enabled: bool) -> io::Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "user home directory is unavailable",
                )
            })?;
        Self::new(
            crate::runtime_paths::rust_support_root(&home).join("Logs"),
            enabled,
        )
    }

    /// Starts a logger with an injected clock and per-file byte limit.
    ///
    /// The minimum limit matches the existing Swift diagnostics behavior.
    pub fn with_clock_and_limit(
        directory: impl Into<PathBuf>,
        enabled: bool,
        file_limit: usize,
        clock: Arc<dyn DiagnosticsClock>,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(LoggerState {
                enabled,
                generation: 0,
            }),
            queue: Mutex::new(QueueState {
                commands: VecDeque::new(),
                pending_records: 0,
                pending_controls: 0,
                closed: false,
            }),
            ready: Condvar::new(),
            directory: directory.into(),
            file_limit: file_limit.max(MIN_FILE_LIMIT),
            clock,
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("g-calendar-diagnostics".to_owned())
            .spawn(move || worker_loop(worker_shared))?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    /// Returns whether diagnostics are currently enabled.
    pub fn is_enabled(&self) -> bool {
        lock(&self.shared.state).enabled
    }

    /// Returns the fixed local directory used by this logger.
    pub fn directory(&self) -> &Path {
        &self.shared.directory
    }

    /// Creates or validates the private log directory before revealing it in
    /// Finder. The worker performs the same check before writing or clearing.
    pub fn prepare_directory(&self) -> io::Result<()> {
        ensure_private_directory(&self.shared.directory)
    }

    /// Enables or disables local logging and invalidates queued records from
    /// the previous setting generation.
    pub fn set_enabled(&self, enabled: bool) {
        {
            let mut state = lock(&self.shared.state);
            state.enabled = enabled;
            state.generation = state.generation.wrapping_add(1);
        }

        let now = self.shared.clock.now();
        let mut queue = lock(&self.shared.queue);
        if !queue.closed && queue.pending_controls < MAX_PENDING_CONTROLS {
            queue.pending_controls += 1;
            queue.commands.push_back(Command::Prune(now));
            self.shared.ready.notify_one();
        }
    }

    /// Queues a safe diagnostic record without blocking for disk I/O.
    /// Returns `false` when disabled or when the bounded queue is full.
    pub fn record(
        &self,
        event: DiagnosticEvent,
        operation: Option<GoogleOperation>,
        outcome: Option<DiagnosticOutcome>,
        duration_ms: Option<i64>,
    ) -> bool {
        self.record_inner(event, operation, outcome, duration_ms, None, None)
    }

    pub fn record_oauth_failure(&self, failure: OAuthDiagnosticFailure) -> bool {
        self.record_inner(
            DiagnosticEvent::OAuthFailed,
            None,
            Some(DiagnosticOutcome::Failure),
            None,
            Some(failure),
            None,
        )
    }

    pub fn record_keychain_failure(&self, failure: KeychainDiagnosticFailure) -> bool {
        self.record_inner(
            DiagnosticEvent::KeychainFailed,
            None,
            Some(DiagnosticOutcome::Failure),
            None,
            None,
            Some(failure),
        )
    }

    fn record_inner(
        &self,
        event: DiagnosticEvent,
        operation: Option<GoogleOperation>,
        outcome: Option<DiagnosticOutcome>,
        duration_ms: Option<i64>,
        oauth_failure: Option<OAuthDiagnosticFailure>,
        keychain_failure: Option<KeychainDiagnosticFailure>,
    ) -> bool {
        let generation = {
            let state = lock(&self.shared.state);
            if !state.enabled {
                return false;
            }
            state.generation
        };
        let record = QueuedRecord {
            generation,
            time: self.shared.clock.now(),
            event,
            operation,
            outcome,
            duration_ms: duration_ms.map(|value| value.max(0)),
            oauth_failure,
            keychain_failure,
        };

        let mut queue = lock(&self.shared.queue);
        if queue.closed || queue.pending_records >= MAX_PENDING_RECORDS {
            return false;
        }
        queue.pending_records += 1;
        queue.commands.push_back(Command::Record(record));
        self.shared.ready.notify_one();
        true
    }

    /// Schedules deletion of managed diagnostic files. The returned receiver
    /// completes after cleanup and never blocks the caller on file I/O.
    pub fn clear_async(&self) -> Result<mpsc::Receiver<io::Result<()>>, DiagnosticsError> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let mut queue = lock(&self.shared.queue);
        if queue.closed {
            return Err(DiagnosticsError::Closed);
        }
        if queue.pending_controls >= MAX_PENDING_CONTROLS {
            return Err(DiagnosticsError::QueueFull);
        }
        {
            let mut state = lock(&self.shared.state);
            state.generation = state.generation.wrapping_add(1);
        }
        queue.pending_controls += 1;
        queue.commands.push_back(Command::Clear(sender));
        self.shared.ready.notify_one();
        Ok(receiver)
    }

    /// Waits until commands queued before this call have been processed.
    /// Intended for tests and shutdown coordination, not UI event handlers.
    pub fn flush(&self) -> io::Result<()> {
        let (sender, receiver) = mpsc::sync_channel(1);
        {
            let mut queue = lock(&self.shared.queue);
            while queue.pending_controls >= MAX_PENDING_CONTROLS && !queue.closed {
                queue = self
                    .shared
                    .ready
                    .wait(queue)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if queue.closed {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "diagnostics worker closed",
                ));
            }
            queue.pending_controls += 1;
            queue.commands.push_back(Command::Barrier(sender));
            self.shared.ready.notify_one();
        }
        receiver
            .recv()
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "diagnostics worker closed"))
    }
}

impl Drop for DiagnosticsLogger {
    fn drop(&mut self) {
        {
            let mut queue = lock(&self.shared.queue);
            queue.closed = true;
            self.shared.ready.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn worker_loop(shared: Arc<Shared>) {
    let mut files = FileState::default();
    loop {
        let command = {
            let mut queue = lock(&shared.queue);
            while queue.commands.is_empty() && !queue.closed {
                queue = shared
                    .ready
                    .wait(queue)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if queue.commands.is_empty() && queue.closed {
                return;
            }
            queue
                .commands
                .pop_front()
                .expect("queue checked as nonempty")
        };

        match command {
            Command::Record(record) => {
                let accepted = {
                    let state = lock(&shared.state);
                    state.enabled && state.generation == record.generation
                };
                if accepted {
                    let _ = append_record(&shared, &mut files, &record);
                }
                let mut queue = lock(&shared.queue);
                queue.pending_records = queue.pending_records.saturating_sub(1);
                shared.ready.notify_all();
            }
            Command::Prune(now) => {
                if prune(&shared.directory, now).is_ok() {
                    files.last_prune = Some(now);
                }
                finish_control(&shared);
            }
            Command::Clear(reply) => {
                let result = clear_files(&shared.directory);
                files.last_prune = None;
                let _ = reply.send(result);
                finish_control(&shared);
            }
            Command::Barrier(reply) => {
                let _ = reply.send(());
                finish_control(&shared);
            }
            #[cfg(test)]
            Command::Hold(release) => {
                let _ = release.recv();
                finish_control(&shared);
            }
        }
    }
}

#[derive(Default)]
struct FileState {
    last_prune: Option<SystemTime>,
}

fn finish_control(shared: &Shared) {
    let mut queue = lock(&shared.queue);
    queue.pending_controls = queue.pending_controls.saturating_sub(1);
    shared.ready.notify_all();
}

fn append_record(shared: &Shared, files: &mut FileState, record: &QueuedRecord) -> io::Result<()> {
    ensure_private_directory(&shared.directory)?;
    let bytes = encode_record(record)?;
    let now = record.time;
    if files.last_prune.is_none_or(|last| {
        now.duration_since(last).unwrap_or_default() >= Duration::from_secs(3600)
    }) {
        prune(&shared.directory, now)?;
        files.last_prune = Some(now);
    }

    let day = unix_seconds(now).floor() as i64 / 86_400;
    let current = managed_path(&shared.directory, day, 0);
    let previous = managed_path(&shared.directory, day, 1);
    let current_size = fs::metadata(&current)
        .map(|metadata| metadata.len() as usize)
        .unwrap_or(0);
    if current_size.saturating_add(bytes.len()) > shared.file_limit {
        if is_regular_file(&previous) {
            fs::remove_file(&previous)?;
        }
        if is_regular_file(&current) {
            fs::rename(&current, &previous)?;
        }
    }

    let mut file = open_private_append(&current)?;
    file.write_all(&bytes)?;
    if current_size == 0 {
        prune(&shared.directory, now)?;
        files.last_prune = Some(now);
    }
    Ok(())
}

fn encode_record(record: &QueuedRecord) -> io::Result<Vec<u8>> {
    let mut object = Map::new();
    object.insert(
        "time".to_owned(),
        Number::from_f64(unix_seconds(record.time))
            .map(Value::Number)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid log time"))?,
    );
    object.insert(
        "event".to_owned(),
        Value::String(record.event.as_str().to_owned()),
    );
    if let Some(operation) = record.operation {
        object.insert(
            "operation".to_owned(),
            Value::String(operation.as_str().to_owned()),
        );
    }
    if let Some(outcome) = record.outcome {
        object.insert(
            "outcome".to_owned(),
            Value::String(outcome.as_str().to_owned()),
        );
    }
    if let Some(duration_ms) = record.duration_ms {
        object.insert(
            "duration_ms".to_owned(),
            Value::Number((duration_ms.max(0) as u64).into()),
        );
    }
    if let Some(failure) = record.oauth_failure {
        object.insert(
            "oauthStage".to_owned(),
            Value::String(failure.stage.as_str().to_owned()),
        );
        object.insert(
            "reason".to_owned(),
            Value::String(failure.reason.as_str().to_owned()),
        );
        if let Some(status) = failure.status.filter(|status| (100..=599).contains(status)) {
            object.insert("httpStatus".to_owned(), Value::Number(status.into()));
        }
    }
    if let Some(failure) = record.keychain_failure {
        object.insert(
            "keychainStage".to_owned(),
            Value::String(failure.stage.as_str().to_owned()),
        );
        object.insert(
            "itemKind".to_owned(),
            Value::String(failure.item.as_str().to_owned()),
        );
        object.insert("osStatus".to_owned(), Value::Number(failure.status.into()));
    }
    let mut bytes = serde_json::to_vec(&Value::Object(object))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "could not encode log entry"))?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn clear_files(directory: &Path) -> io::Result<()> {
    let files = managed_files(directory)?;
    for file in files {
        fs::remove_file(file)?;
    }
    Ok(())
}

fn prune(directory: &Path, now: SystemTime) -> io::Result<()> {
    let cutoff = unix_seconds(now) - RETENTION.as_secs_f64();
    let mut files = managed_files(directory)?;
    for file in &files {
        let Some(day) = managed_day(file) else {
            continue;
        };
        if (day as f64) * 86_400.0 < cutoff {
            fs::remove_file(file)?;
        }
    }
    files = managed_files(directory)?;
    files.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
    let excess = files.len().saturating_sub(MAX_FILES);
    for file in files.into_iter().take(excess) {
        fs::remove_file(file)?;
    }
    Ok(())
}

fn managed_files(directory: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::symlink_metadata(directory) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => return Err(not_real_directory_error()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() || managed_day(&entry.path()).is_none() {
            continue;
        }
        files.push(entry.path());
    }
    Ok(files)
}

fn managed_day(path: &Path) -> Option<i64> {
    let name = path.file_name()?.to_str()?;
    let mut parts = name.split('.');
    let day = parts.next()?.parse::<i64>().ok()?;
    let slot = parts.next()?;
    if !matches!(slot, "0" | "1") || parts.next()? != "jsonl" || parts.next().is_some() {
        return None;
    }
    Some(day)
}

fn managed_path(directory: &Path, day: i64, slot: u8) -> PathBuf {
    directory.join(format!("{day}.{slot}.jsonl"))
}

fn ensure_private_directory(directory: &Path) -> io::Result<()> {
    match fs::symlink_metadata(directory) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => return Err(not_real_directory_error()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir_all(directory)?,
        Err(error) => return Err(error),
    }
    if !fs::symlink_metadata(directory)?.file_type().is_dir() {
        return Err(not_real_directory_error());
    }
    set_mode(directory, 0o700)
}

fn not_real_directory_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "diagnostic path is not a real directory",
    )
}

fn open_private_append(path: &Path) -> io::Result<File> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "diagnostic path is not a regular file",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    set_mode(path, 0o600)?;
    Ok(file)
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_file())
        .unwrap_or(false)
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

fn unix_seconds(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::{
        Command, DiagnosticEvent, DiagnosticOutcome, DiagnosticsClock, DiagnosticsError,
        DiagnosticsLogger,
    };
    use crate::google_request::GoogleOperation;
    use serde_json::Value;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    struct FakeClock(Mutex<SystemTime>);

    impl FakeClock {
        fn new(time: SystemTime) -> Self {
            Self(Mutex::new(time))
        }

        fn set(&self, time: SystemTime) {
            *self.0.lock().unwrap() = time;
        }
    }

    impl DiagnosticsClock for FakeClock {
        fn now(&self) -> SystemTime {
            *self.0.lock().unwrap()
        }
    }

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(label: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "g-calendar-diagnostics-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn at_epoch(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn logger(directory: &TestDirectory, clock: Arc<FakeClock>, limit: usize) -> DiagnosticsLogger {
        DiagnosticsLogger::with_clock_and_limit(directory.0.clone(), true, limit, clock).unwrap()
    }

    fn managed_logs(directory: &TestDirectory) -> Vec<PathBuf> {
        fs::read_dir(&directory.0)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "jsonl")
            })
            .collect()
    }

    #[test]
    fn logs_rotate_expire_and_use_private_files_with_closed_schema() {
        let directory = TestDirectory::new("rotation");
        let now = at_epoch(1_800_000_000);
        let clock = Arc::new(FakeClock::new(now - Duration::from_secs(8 * 86_400)));
        let logger = logger(&directory, clock.clone(), 512);
        assert!(logger.record(DiagnosticEvent::Launch, None, None, None));
        logger.flush().unwrap();

        clock.set(now);
        for _ in 0..100 {
            assert!(logger.record(
                DiagnosticEvent::RequestFinished,
                Some(GoogleOperation::EventInsert),
                Some(DiagnosticOutcome::Success),
                Some(42),
            ));
        }
        logger.flush().unwrap();

        let files = managed_logs(&directory);
        assert!(files.len() <= 2, "two daily rotation files are retained");
        for file in files {
            let bytes = fs::read(&file).unwrap();
            assert!(bytes.len() <= 512, "rotated log exceeds configured bound");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(&file).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
            let contents = String::from_utf8(bytes).unwrap();
            for line in contents.lines() {
                let entry: Value = serde_json::from_str(line).unwrap();
                let keys = entry
                    .as_object()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>();
                assert!(keys.iter().all(|key| {
                    ["time", "event", "operation", "outcome", "duration_ms"].contains(&key.as_str())
                }));
                assert_eq!(entry["operation"], "calendar.events.insert");
                assert_eq!(entry["duration_ms"], 42);
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&directory.0).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        assert!(
            !directory
                .0
                .join(format!(
                    "{}.0.jsonl",
                    (now - Duration::from_secs(8 * 86_400))
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_secs()
                        / 86_400
                ))
                .exists()
        );
    }

    #[test]
    fn disabling_invalidates_queued_generation_and_stops_new_records() {
        let directory = TestDirectory::new("disable");
        let clock = Arc::new(FakeClock::new(at_epoch(1_800_000_000)));
        let logger = logger(&directory, clock, 512);

        let (release_sender, release_receiver) = mpsc::channel();
        {
            let mut queue = super::lock(&logger.shared.queue);
            queue.pending_controls += 1;
            queue.commands.push_back(Command::Hold(release_receiver));
            logger.shared.ready.notify_one();
        }
        assert!(logger.record(DiagnosticEvent::Launch, None, None, None));
        logger.set_enabled(false);
        release_sender.send(()).unwrap();
        logger.flush().unwrap();

        assert!(!logger.record(DiagnosticEvent::MutationStarted, None, None, None));
        assert!(managed_logs(&directory).is_empty());
        assert!(!logger.is_enabled());
    }

    #[test]
    fn record_queue_rejects_entries_after_its_bound() {
        let directory = TestDirectory::new("bounded-queue");
        let clock = Arc::new(FakeClock::new(at_epoch(1_800_000_000)));
        let logger = logger(&directory, clock, 512);
        let (release_sender, release_receiver) = mpsc::channel();
        {
            let mut queue = super::lock(&logger.shared.queue);
            queue.pending_controls += 1;
            queue.commands.push_back(Command::Hold(release_receiver));
            logger.shared.ready.notify_one();
        }

        for _ in 0..super::MAX_PENDING_RECORDS {
            assert!(logger.record(DiagnosticEvent::Launch, None, None, None));
        }
        assert!(!logger.record(DiagnosticEvent::Launch, None, None, None));
        release_sender.send(()).unwrap();
        logger.flush().unwrap();
    }

    #[test]
    fn clear_removes_only_managed_files_even_while_logging_is_disabled() {
        let directory = TestDirectory::new("clear");
        let clock = Arc::new(FakeClock::new(at_epoch(1_800_000_000)));
        let logger = logger(&directory, clock, 512);
        assert!(logger.record(
            DiagnosticEvent::RequestFinished,
            Some(GoogleOperation::EventInsert),
            Some(DiagnosticOutcome::Timeout),
            Some(-2),
        ));
        logger.flush().unwrap();
        logger.set_enabled(false);
        logger.flush().unwrap();

        fs::write(directory.0.join("keep.txt"), b"untouched").unwrap();
        fs::write(directory.0.join("1.2.jsonl"), b"not managed").unwrap();
        let receiver = logger.clear_async().unwrap();
        receiver
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        let mut remaining = fs::read_dir(&directory.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        remaining.sort();
        assert_eq!(
            remaining,
            vec!["1.2.jsonl".to_owned(), "keep.txt".to_owned()]
        );
        assert!(logger.clear_async().is_ok());
        logger.flush().unwrap();
    }

    #[test]
    fn clear_reports_closed_or_full_control_queue() {
        let directory = TestDirectory::new("queue");
        let clock = Arc::new(FakeClock::new(at_epoch(1_800_000_000)));
        let logger = logger(&directory, clock, 512);
        {
            let mut queue = super::lock(&logger.shared.queue);
            queue.pending_controls = super::MAX_PENDING_CONTROLS;
        }
        assert_eq!(
            logger.clear_async().err(),
            Some(DiagnosticsError::QueueFull)
        );
        {
            let mut queue = super::lock(&logger.shared.queue);
            queue.pending_controls = 0;
            queue.closed = true;
        }
        assert_eq!(logger.clear_async().err(), Some(DiagnosticsError::Closed));
    }

    #[test]
    fn pruning_enforces_fourteen_file_cap_and_exact_managed_names() {
        let directory = TestDirectory::new("file-cap");
        let now = at_epoch(1_800_000_000);
        let current_day = now.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 / 86_400;
        for offset in 1..=15 {
            fs::write(
                directory
                    .0
                    .join(format!("{}.0.jsonl", current_day + offset)),
                b"future fixture",
            )
            .unwrap();
        }
        fs::write(directory.0.join("000.00.jsonl"), b"not managed").unwrap();

        super::prune(&directory.0, now).unwrap();
        assert_eq!(super::managed_files(&directory.0).unwrap().len(), 14);
        assert!(directory.0.join("000.00.jsonl").exists());
        assert!(
            !directory
                .0
                .join(format!("{}.0.jsonl", current_day + 1))
                .exists()
        );
    }

    #[cfg(unix)]
    #[test]
    fn log_directory_symlinks_are_rejected_without_touching_the_target() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let target = TestDirectory::new("symlink-target");
        let link = TestDirectory::new("symlink-path");
        fs::remove_dir(&link.0).unwrap();
        symlink(&target.0, &link.0).unwrap();
        let managed = target.0.join("21000.0.jsonl");
        let unrelated = target.0.join("keep.txt");
        fs::write(&managed, b"existing managed log").unwrap();
        fs::write(&unrelated, b"leave intact").unwrap();
        let target_mode = fs::metadata(&target.0).unwrap().permissions().mode() & 0o777;
        let clock = Arc::new(FakeClock::new(at_epoch(1_800_000_000)));
        let logger = logger(&link, clock, 512);

        let clear = logger.clear_async().unwrap();
        assert!(clear.recv_timeout(Duration::from_secs(2)).unwrap().is_err());
        assert!(logger.record(DiagnosticEvent::Launch, None, None, None));
        logger.flush().unwrap();

        assert_eq!(fs::read(&managed).unwrap(), b"existing managed log");
        assert_eq!(fs::read(&unrelated).unwrap(), b"leave intact");
        assert_eq!(
            fs::metadata(&target.0).unwrap().permissions().mode() & 0o777,
            target_mode
        );
    }
}
