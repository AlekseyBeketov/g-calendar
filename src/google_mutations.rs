//! Explicit, journaled writes to the Google Calendar and Tasks REST APIs.
//!
//! The live service submits each write once, then proves its result with exact
//! reads. An unresolved journal entry blocks later writes until read-only
//! recovery succeeds. Demo mutations use a separate in-memory service and do
//! not accept a REST executor or a live journal.

use crate::domain::{
    CalendarEvent, CalendarEventIdentity, CalendarInfo, DateOnly, EventTime, GoogleTask,
    ModelError, TaskList, TaskSelectionIdentity,
};
use crate::google_request::{
    GoogleOperation, GoogleRequest, GoogleRequestBuilder, MutationAuthorization,
};
use crate::google_runner::{GoogleRunnerError, ProcessResult, RunnerClock};
use crate::google_service::{GoogleReadError, GoogleReadService, GoogleRequestExecutor};
use chrono::{DateTime, SecondsFormat, Timelike};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const RESPONSE_LIMIT: usize = 2 * 1_024 * 1_024;
const JOURNAL_LIMIT: u64 = 256 * 1_024;

/// Safe failure surface. Identifiers, request bodies, account names and
/// provider response payloads are deliberately excluded from diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoogleMutationError {
    InvalidInput(&'static str),
    AuthorizationRequired,
    PendingVerification,
    UnknownIdentity,
    JournalBusy,
    JournalCorrupt,
    JournalUnavailable,
    TaskMoveMetadataUnavailable,
    Unsubmitted,
    OutcomeUnknown,
    ApiStatus(u16),
    VerificationFailed,
    InvalidResponse(&'static str),
    Runner(GoogleRunnerError),
    Read(GoogleReadError),
}

impl fmt::Display for GoogleMutationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(field) => {
                write!(formatter, "invalid Google mutation input: {field}")
            }
            Self::AuthorizationRequired => {
                formatter.write_str("Google mutation authorization is required")
            }
            Self::PendingVerification => {
                formatter.write_str("a previous Google mutation still needs verification")
            }
            Self::UnknownIdentity => {
                formatter.write_str("the mutation result has no resource identity to verify")
            }
            Self::JournalBusy => formatter.write_str("another Google mutation is being verified"),
            Self::JournalCorrupt => {
                formatter.write_str("the Google mutation journal cannot be read safely")
            }
            Self::JournalUnavailable => {
                formatter.write_str("the Google mutation journal is unavailable")
            }
            Self::TaskMoveMetadataUnavailable => formatter
                .write_str("local task metadata could not be prepared for the verified move"),
            Self::Unsubmitted => formatter.write_str("the Google mutation was not submitted"),
            Self::OutcomeUnknown => formatter
                .write_str("the Google mutation outcome is unknown; verify before writing again"),
            Self::ApiStatus(status) => write!(formatter, "Google API returned HTTP {status}"),
            Self::VerificationFailed => {
                formatter.write_str("Google did not confirm the requested mutation")
            }
            Self::InvalidResponse(code) => {
                write!(formatter, "invalid Google mutation response: {code}")
            }
            Self::Runner(error) => fmt::Display::fmt(error, formatter),
            Self::Read(error) => fmt::Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for GoogleMutationError {}

#[derive(Clone, PartialEq, Eq)]
pub enum GoogleMutationResult {
    CalendarVerified(CalendarInfo),
    EventVerified(CalendarEvent),
    TaskListVerified(TaskList),
    TaskVerified(GoogleTask),
    CompletedTasksDeleted(Vec<TaskSelectionIdentity>),
    ResourceDeleted,
}

impl fmt::Debug for GoogleMutationResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::CalendarVerified(_) => "CalendarVerified",
            Self::EventVerified(_) => "EventVerified",
            Self::TaskListVerified(_) => "TaskListVerified",
            Self::TaskVerified(_) => "TaskVerified",
            Self::CompletedTasksDeleted(_) => "CompletedTasksDeleted",
            Self::ResourceDeleted => "ResourceDeleted",
        };
        formatter.write_str(name)
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub enum MutationDraftValue<T> {
    #[default]
    Keep,
    Set(T),
    Clear,
}

#[derive(Clone, PartialEq, Eq)]
pub enum EventTimeDraft {
    AllDay(DateOnly),
    Timed {
        instant: DateTime<chrono::FixedOffset>,
        time_zone: Option<String>,
    },
}

impl EventTimeDraft {
    fn json(&self) -> Value {
        match self {
            Self::AllDay(date) => json!({"date": date.to_string()}),
            Self::Timed { instant, time_zone } => {
                let rounded = instant.with_nanosecond(0).unwrap_or(*instant);
                let mut value = Map::new();
                value.insert(
                    "dateTime".to_owned(),
                    Value::String(rounded.to_rfc3339_opts(SecondsFormat::Secs, true)),
                );
                if let Some(time_zone) = time_zone {
                    value.insert("timeZone".to_owned(), Value::String(time_zone.clone()));
                }
                Value::Object(value)
            }
        }
    }
}

impl fmt::Debug for EventTimeDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AllDay(_) => formatter.write_str("AllDay([REDACTED])"),
            Self::Timed { time_zone, .. } => formatter
                .debug_struct("Timed")
                .field("instant", &"[REDACTED]")
                .field("time_zone", &time_zone.as_ref().map(|_| "[REDACTED]"))
                .finish(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct EventDraft {
    pub summary: String,
    pub location: Option<String>,
    pub start: EventTimeDraft,
    pub end: EventTimeDraft,
}

impl fmt::Debug for EventDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EventDraft")
            .field("summary", &"[REDACTED]")
            .field("location", &self.location.as_ref().map(|_| "[REDACTED]"))
            .field("start", &self.start)
            .field("end", &self.end)
            .finish()
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct EventPatch {
    pub summary: Option<String>,
    pub location: Option<String>,
    pub start: Option<EventTimeDraft>,
    pub end: Option<EventTimeDraft>,
}

impl fmt::Debug for EventPatch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EventPatch")
            .field("summary", &self.summary.as_ref().map(|_| "[REDACTED]"))
            .field("location", &self.location.as_ref().map(|_| "[REDACTED]"))
            .field("start", &self.start)
            .field("end", &self.end)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct CalendarDraft {
    pub summary: String,
    pub time_zone: String,
}

impl fmt::Debug for CalendarDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CalendarDraft")
            .field("summary", &"[REDACTED]")
            .field("time_zone", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct TaskListDraft {
    pub title: String,
}

impl fmt::Debug for TaskListDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TaskListDraft")
            .field("title", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct TaskDraft {
    pub title: String,
    pub notes: Option<String>,
    pub due: Option<DateOnly>,
}

impl fmt::Debug for TaskDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TaskDraft")
            .field("title", &"[REDACTED]")
            .field("notes", &self.notes.as_ref().map(|_| "[REDACTED]"))
            .field("has_due", &self.due.is_some())
            .finish()
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct TaskPatch {
    pub title: Option<String>,
    pub notes: Option<String>,
    /// `Keep` leaves the due date unchanged; `Clear` sends explicit JSON null.
    pub due: MutationDraftValue<DateOnly>,
}

impl fmt::Debug for TaskPatch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TaskPatch")
            .field("title", &self.title.as_ref().map(|_| "[REDACTED]"))
            .field("notes", &self.notes.as_ref().map(|_| "[REDACTED]"))
            .field(
                "due",
                &match self.due {
                    MutationDraftValue::Keep => "keep",
                    MutationDraftValue::Set(_) => "set",
                    MutationDraftValue::Clear => "clear",
                },
            )
            .finish()
    }
}

/// A durable store lease spans a write and its exact read-back, serializing
/// mutation attempts across app instances.
pub trait MutationJournalLease {
    fn load(&mut self, namespace: &str) -> Result<Option<PendingMutation>, GoogleMutationError>;
    fn save(&mut self, record: &PendingMutation) -> Result<(), GoogleMutationError>;
    fn clear(&mut self, namespace: &str, attempt_id: &str) -> Result<(), GoogleMutationError>;
}

pub trait MutationJournalStore: Send + Sync {
    fn acquire(
        &self,
        namespace: &str,
    ) -> Result<Box<dyn MutationJournalLease + '_>, GoogleMutationError>;
}

/// A local app hook used only after a task move has been verified by exact
/// destination read-back and source absence, but before its durable journal is
/// cleared. Implementations should prepare destination-local state idempotently.
pub trait VerifiedTaskMoveHook: Send + Sync {
    fn prepare_verified_move(
        &self,
        source: &TaskSelectionIdentity,
        destination: &GoogleTask,
    ) -> Result<(), VerifiedTaskMoveHookError>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerifiedTaskMoveHookError;

impl fmt::Display for VerifiedTaskMoveHookError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("verified task move could not prepare local state")
    }
}

impl std::error::Error for VerifiedTaskMoveHookError {}

#[derive(Default)]
pub struct MemoryMutationJournalStore {
    records: Mutex<HashMap<String, PendingMutation>>,
}

impl MutationJournalStore for MemoryMutationJournalStore {
    fn acquire(
        &self,
        namespace: &str,
    ) -> Result<Box<dyn MutationJournalLease + '_>, GoogleMutationError> {
        if !is_account_namespace(namespace) {
            return Err(GoogleMutationError::InvalidInput("account_namespace"));
        }
        let guard = self
            .records
            .lock()
            .map_err(|_| GoogleMutationError::JournalUnavailable)?;
        Ok(Box::new(MemoryJournalLease { guard }))
    }
}

struct MemoryJournalLease<'a> {
    guard: MutexGuard<'a, HashMap<String, PendingMutation>>,
}

impl MutationJournalLease for MemoryJournalLease<'_> {
    fn load(&mut self, namespace: &str) -> Result<Option<PendingMutation>, GoogleMutationError> {
        let record = self.guard.get(namespace).cloned();
        if let Some(record) = &record {
            validate_pending(record, namespace)?;
        }
        Ok(record)
    }

    fn save(&mut self, record: &PendingMutation) -> Result<(), GoogleMutationError> {
        validate_pending(record, &record.account_namespace)?;
        self.guard
            .insert(record.account_namespace.clone(), record.clone());
        Ok(())
    }

    fn clear(&mut self, namespace: &str, attempt_id: &str) -> Result<(), GoogleMutationError> {
        match self.guard.get(namespace) {
            Some(record) if record.attempt_id == attempt_id => {
                self.guard.remove(namespace);
                Ok(())
            }
            _ => Err(GoogleMutationError::PendingVerification),
        }
    }
}

/// Atomic JSON journal located under the account's existing `rest/{namespace}`
/// profile directory. Debug output never reveals its filesystem path.
pub struct FileMutationJournalStore {
    namespace: String,
    path: PathBuf,
    lock_path: PathBuf,
}

impl fmt::Debug for FileMutationJournalStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileMutationJournalStore")
            .field("account_namespace", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl FileMutationJournalStore {
    pub fn application_account(namespace: &str) -> Result<Self, GoogleMutationError> {
        if !is_account_namespace(namespace) {
            return Err(GoogleMutationError::InvalidInput("account_namespace"));
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .ok_or(GoogleMutationError::JournalUnavailable)?;
        let profile = crate::runtime_paths::rust_support_root(&home)
            .join("rest")
            .join(namespace);
        Ok(Self::at_path(
            namespace,
            profile.join("pending-verification.json"),
        ))
    }

    /// Resolves the Rust-owned journal for the optional gws transport. The
    /// legacy gws journal remains at the Application Support root with its
    /// original schema, so this path keeps the two formats from overwriting
    /// each other. Callers must fail closed when the legacy journal exists.
    pub fn application_gws_profile(namespace: &str) -> Result<Self, GoogleMutationError> {
        if !is_account_namespace(namespace) {
            return Err(GoogleMutationError::InvalidInput("account_namespace"));
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .ok_or(GoogleMutationError::JournalUnavailable)?;
        let profile = crate::runtime_paths::rust_support_root(&home)
            .join("gws")
            .join(namespace);
        Ok(Self::at_path(
            namespace,
            profile.join("pending-verification.json"),
        ))
    }

    pub fn at_path(namespace: &str, path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let mut lock_name = path.file_name().unwrap_or_default().to_os_string();
        lock_name.push(".lock");
        let lock_path = path.with_file_name(lock_name);
        Self {
            namespace: namespace.to_owned(),
            path,
            lock_path,
        }
    }
}

impl MutationJournalStore for FileMutationJournalStore {
    fn acquire(
        &self,
        namespace: &str,
    ) -> Result<Box<dyn MutationJournalLease + '_>, GoogleMutationError> {
        if namespace != self.namespace || !is_account_namespace(namespace) {
            return Err(GoogleMutationError::InvalidInput("account_namespace"));
        }
        let parent = self
            .path
            .parent()
            .ok_or(GoogleMutationError::JournalUnavailable)?;
        fs::create_dir_all(parent).map_err(|_| GoogleMutationError::JournalUnavailable)?;
        set_private_directory_permissions(parent)?;
        let lock = open_lock_file(&self.lock_path)?;
        acquire_file_lock(&lock)?;
        Ok(Box::new(FileJournalLease {
            namespace: self.namespace.clone(),
            path: &self.path,
            lock,
        }))
    }
}

struct FileJournalLease<'a> {
    namespace: String,
    path: &'a Path,
    lock: File,
}

impl MutationJournalLease for FileJournalLease<'_> {
    fn load(&mut self, namespace: &str) -> Result<Option<PendingMutation>, GoogleMutationError> {
        self.ensure_namespace(namespace)?;
        let file = match open_journal_read(self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(GoogleMutationError::JournalCorrupt),
        };
        set_private_file_permissions(&file)?;
        let mut bytes = Vec::new();
        file.take(JOURNAL_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| GoogleMutationError::JournalCorrupt)?;
        if bytes.len() as u64 > JOURNAL_LIMIT {
            return Err(GoogleMutationError::JournalCorrupt);
        }
        let record: PendingMutation =
            serde_json::from_slice(&bytes).map_err(|_| GoogleMutationError::JournalCorrupt)?;
        validate_pending(&record, namespace).map_err(|_| GoogleMutationError::JournalCorrupt)?;
        Ok(Some(record))
    }

    fn save(&mut self, record: &PendingMutation) -> Result<(), GoogleMutationError> {
        self.ensure_namespace(&record.account_namespace)?;
        validate_pending(record, &self.namespace)?;
        let bytes =
            serde_json::to_vec(record).map_err(|_| GoogleMutationError::JournalUnavailable)?;
        if bytes.len() as u64 > JOURNAL_LIMIT {
            return Err(GoogleMutationError::JournalUnavailable);
        }
        persist_atomically(self.path, &bytes)
    }

    fn clear(&mut self, namespace: &str, attempt_id: &str) -> Result<(), GoogleMutationError> {
        self.ensure_namespace(namespace)?;
        let current = self
            .load(namespace)?
            .ok_or(GoogleMutationError::PendingVerification)?;
        if current.attempt_id != attempt_id {
            return Err(GoogleMutationError::PendingVerification);
        }
        fs::remove_file(self.path).map_err(|_| GoogleMutationError::JournalUnavailable)?;
        sync_parent(self.path)?;
        Ok(())
    }
}

impl FileJournalLease<'_> {
    fn ensure_namespace(&self, namespace: &str) -> Result<(), GoogleMutationError> {
        if namespace == self.namespace {
            Ok(())
        } else {
            Err(GoogleMutationError::InvalidInput("account_namespace"))
        }
    }
}

impl Drop for FileJournalLease<'_> {
    fn drop(&mut self) {
        release_file_lock(&self.lock);
    }
}

#[cfg(target_os = "macos")]
const DARWIN_O_NOFOLLOW: i32 = 0x0000_0100;
#[cfg(target_os = "macos")]
const DARWIN_O_CLOEXEC: i32 = 0x0100_0000;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn flock(fd: std::ffi::c_int, operation: std::ffi::c_int) -> std::ffi::c_int;
}

fn set_private_directory_permissions(path: &Path) -> Result<(), GoogleMutationError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|_| GoogleMutationError::JournalUnavailable)?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn open_lock_file(path: &Path) -> Result<File, GoogleMutationError> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(DARWIN_O_NOFOLLOW | DARWIN_O_CLOEXEC)
            .open(path)
            .map_err(|_| GoogleMutationError::JournalUnavailable)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|_| GoogleMutationError::JournalUnavailable)?;
        Ok(file)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Err(GoogleMutationError::JournalUnavailable)
    }
}

fn set_private_file_permissions(file: &File) -> Result<(), GoogleMutationError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| GoogleMutationError::JournalUnavailable)?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

fn open_journal_read(path: &Path) -> std::io::Result<File> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .read(true)
            .custom_flags(DARWIN_O_NOFOLLOW | DARWIN_O_CLOEXEC)
            .open(path)
    }
    #[cfg(not(target_os = "macos"))]
    OpenOptions::new().read(true).open(path)
}

fn acquire_file_lock(file: &File) -> Result<(), GoogleMutationError> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        const LOCK_EX: i32 = 2;
        const LOCK_NB: i32 = 4;
        // SAFETY: the descriptor belongs to the live File held by the lease;
        // flock does not retain pointers and only changes its advisory lock.
        let result = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
        if result == 0 {
            Ok(())
        } else if std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock {
            Err(GoogleMutationError::JournalBusy)
        } else {
            Err(GoogleMutationError::JournalUnavailable)
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = file;
        Err(GoogleMutationError::JournalUnavailable)
    }
}

fn release_file_lock(file: &File) {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        const LOCK_UN: i32 = 8;
        // SAFETY: the descriptor belongs to the live File; unlocking is safe
        // during Drop and the return value cannot affect memory safety.
        let _ = unsafe { flock(file.as_raw_fd(), LOCK_UN) };
    }
    #[cfg(not(target_os = "macos"))]
    let _ = file;
}

static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

fn persist_atomically(path: &Path, bytes: &[u8]) -> Result<(), GoogleMutationError> {
    let parent = path
        .parent()
        .ok_or(GoogleMutationError::JournalUnavailable)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let sequence = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), sequence));
    let result = (|| {
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)
        }?;
        #[cfg(not(unix))]
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        sync_parent(path).map_err(|_| std::io::Error::other("journal sync failed"))?;
        Ok::<(), std::io::Error>(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result.map_err(|_| GoogleMutationError::JournalUnavailable)
}

fn sync_parent(path: &Path) -> Result<(), GoogleMutationError> {
    let parent = path
        .parent()
        .ok_or(GoogleMutationError::JournalUnavailable)?;
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| GoogleMutationError::JournalUnavailable)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum MutationOperation {
    CalendarInsert,
    EventInsert,
    EventPatch,
    EventDelete,
    TaskListInsert,
    TaskListPatch,
    TaskListDelete,
    TaskInsert,
    TaskPatch,
    TaskMove,
    TaskReorder,
    TaskDelete,
}

impl MutationOperation {
    const fn google(self) -> GoogleOperation {
        match self {
            Self::CalendarInsert => GoogleOperation::CalendarInsert,
            Self::EventInsert => GoogleOperation::EventInsert,
            Self::EventPatch => GoogleOperation::EventPatch,
            Self::EventDelete => GoogleOperation::EventDelete,
            Self::TaskListInsert => GoogleOperation::TaskListInsert,
            Self::TaskListPatch => GoogleOperation::TaskListPatch,
            Self::TaskListDelete => GoogleOperation::TaskListDelete,
            Self::TaskInsert => GoogleOperation::TaskInsert,
            Self::TaskPatch => GoogleOperation::TaskPatch,
            Self::TaskMove => GoogleOperation::TaskMove,
            Self::TaskReorder => GoogleOperation::TaskReorder,
            Self::TaskDelete => GoogleOperation::TaskDelete,
        }
    }

    const fn is_delete(self) -> bool {
        matches!(
            self,
            Self::EventDelete | Self::TaskListDelete | Self::TaskDelete
        )
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingMutation {
    attempt_id: String,
    account_namespace: String,
    operation: MutationOperation,
    started_at_unix_millis: u64,
    resource_id: Option<String>,
    verification: PendingVerification,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    related_completed_deletes: Option<Vec<PendingCompletedDelete>>,
}

impl fmt::Debug for PendingMutation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PendingMutation")
            .field("attempt_id", &"[REDACTED]")
            .field("account_namespace", &"[REDACTED]")
            .field("operation", &self.operation)
            .field(
                "resource_id",
                &self.resource_id.as_ref().map(|_| "[REDACTED]"),
            )
            .field("verification", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum PendingVerification {
    Calendar {
        expected_summary: String,
        expected_time_zone: String,
    },
    Event {
        calendar_id: String,
        expected: EventExpected,
    },
    TaskList {
        expected_title: Option<String>,
    },
    Task {
        task_list_id: String,
        expected: TaskBodyExpected,
    },
    DeleteEvent {
        calendar_id: String,
    },
    DeleteTaskList,
    DeleteTask {
        task_list_id: String,
    },
    DeleteCompletedTask {
        task_list_id: String,
        expected_parent: Option<String>,
    },
    MoveTask {
        source_task_list_id: String,
        source_task_id: String,
        destination_task_list_id: String,
        expected: TaskCarryExpected,
    },
    ReorderTask {
        task_list_id: String,
        task_id: String,
        expected: TaskOrderExpected,
        previous_sibling_id: Option<String>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingCompletedDelete {
    task_list_id: String,
    task_id: String,
    expected_parent: Option<String>,
}

impl PendingCompletedDelete {
    fn identity(&self) -> TaskSelectionIdentity {
        TaskSelectionIdentity {
            task_list_id: self.task_list_id.clone(),
            task_id: self.task_id.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompletedTaskDeletionOutcome {
    pub verified: Vec<TaskSelectionIdentity>,
    pub skipped: usize,
    pub unresolved: Vec<TaskSelectionIdentity>,
    pub failure: Option<GoogleMutationError>,
}

/// Safe lifecycle outcome for one submitted Google mutation. This deliberately
/// carries no resource identity, user content, provider response, or error text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MutationDiagnosticOutcome {
    Verified,
    PendingVerification,
    Rejected,
    Failure,
    Cancelled,
    Timeout,
    InvalidResponse,
}

impl MutationDiagnosticOutcome {
    /// Maps a service result to a closed diagnostic category. Successful
    /// service results have already passed the service's exact read-back gate.
    pub fn from_result(result: &Result<GoogleMutationResult, GoogleMutationError>) -> Self {
        match result {
            Ok(_) => Self::Verified,
            Err(error) => Self::from_error(error),
        }
    }

    /// Maps a service error without exposing its contents to diagnostics.
    pub fn from_error(error: &GoogleMutationError) -> Self {
        mutation_diagnostic_outcome(error)
    }

    /// Maps a completed-task batch result. Any unresolved identity remains
    /// pending verification; identifiers and partial counts are not returned.
    pub fn from_completed_task_deletion(outcome: &CompletedTaskDeletionOutcome) -> Self {
        if !outcome.unresolved.is_empty() {
            return Self::PendingVerification;
        }
        if let Some(error) = &outcome.failure {
            return if outcome.verified.is_empty() && outcome.skipped == 0 {
                Self::from_error(error)
            } else {
                Self::Failure
            };
        }
        if outcome.skipped > 0 {
            return Self::Failure;
        }
        Self::Verified
    }
}

/// Receives only fixed operation/outcome categories and optional elapsed time.
pub trait MutationDiagnosticsObserver: Send + Sync {
    fn mutation_finished(
        &self,
        operation: GoogleOperation,
        outcome: MutationDiagnosticOutcome,
        duration: Option<Duration>,
    );
}

impl fmt::Debug for PendingVerification {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Calendar { .. } => "Calendar",
            Self::Event { .. } => "Event",
            Self::TaskList { .. } => "TaskList",
            Self::Task { .. } => "Task",
            Self::DeleteEvent { .. } => "DeleteEvent",
            Self::DeleteTaskList => "DeleteTaskList",
            Self::DeleteTask { .. } => "DeleteTask",
            Self::DeleteCompletedTask { .. } => "DeleteCompletedTask",
            Self::MoveTask { .. } => "MoveTask",
            Self::ReorderTask { .. } => "ReorderTask",
        };
        formatter.write_str(name)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EventExpected {
    summary: Option<String>,
    location: Option<String>,
    start: Option<EventTimeExpected>,
    end: Option<EventTimeExpected>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum EventTimeExpected {
    AllDay {
        date: DateOnly,
    },
    Timed {
        instant: DateTime<chrono::FixedOffset>,
        time_zone: Option<String>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskBodyExpected {
    title: Option<String>,
    notes: Option<String>,
    due: DueExpectation,
    completed: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "date", rename_all = "snake_case")]
enum DueExpectation {
    Ignore,
    Exact(DateOnly),
    Absent,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskCarryExpected {
    title: String,
    notes: Option<String>,
    due: Option<DateOnly>,
    completed: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskOrderExpected {
    title: String,
    notes: Option<String>,
    due: Option<DateOnly>,
    completed: bool,
    parent: Option<String>,
}

static NEXT_ATTEMPT: AtomicU64 = AtomicU64::new(0);

impl PendingMutation {
    fn new(
        namespace: &str,
        operation: MutationOperation,
        resource_id: Option<String>,
        verification: PendingVerification,
        now: SystemTime,
    ) -> Self {
        let sequence = NEXT_ATTEMPT.fetch_add(1, Ordering::Relaxed);
        let millis = now
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        Self {
            attempt_id: format!("{millis:016x}-{:08x}-{sequence:016x}", std::process::id()),
            account_namespace: namespace.to_owned(),
            operation,
            started_at_unix_millis: millis,
            resource_id,
            verification,
            related_completed_deletes: None,
        }
    }

    fn capture_resource_id(&mut self, response: &[u8]) -> Result<(), GoogleMutationError> {
        if self.resource_id.is_some() && self.operation != MutationOperation::TaskMove {
            return Ok(());
        }
        let id = serde_json::from_slice::<Value>(response)
            .ok()
            .and_then(|value| value.get("id")?.as_str().map(str::to_owned))
            .filter(|id| valid_resource_id(id));
        if let Some(id) = id {
            self.resource_id = Some(id);
        } else if self.operation == MutationOperation::TaskMove
            && self.resource_id.is_none()
            && let PendingVerification::MoveTask { source_task_id, .. } = &self.verification
        {
            self.resource_id = Some(source_task_id.clone());
        }
        Ok(())
    }
}

fn validate_pending(
    record: &PendingMutation,
    expected_namespace: &str,
) -> Result<(), GoogleMutationError> {
    if !is_account_namespace(expected_namespace)
        || record.account_namespace != expected_namespace
        || !valid_attempt_id(&record.attempt_id)
        || record
            .resource_id
            .as_deref()
            .is_some_and(|id| !valid_resource_id(id))
    {
        return Err(GoogleMutationError::JournalCorrupt);
    }
    let bounded = |value: &str| !value.is_empty() && value.len() <= 16 * 1024;
    let shape_matches = match (&record.operation, &record.verification) {
        (
            MutationOperation::CalendarInsert,
            PendingVerification::Calendar {
                expected_summary,
                expected_time_zone,
            },
        ) => bounded(expected_summary) && bounded(expected_time_zone),
        (
            MutationOperation::EventInsert | MutationOperation::EventPatch,
            PendingVerification::Event {
                calendar_id,
                expected,
            },
        ) => valid_resource_id(calendar_id) && event_expected_is_bounded(expected),
        (
            MutationOperation::TaskListInsert | MutationOperation::TaskListPatch,
            PendingVerification::TaskList { expected_title },
        ) => expected_title.as_deref().is_none_or(bounded),
        (
            MutationOperation::TaskInsert | MutationOperation::TaskPatch,
            PendingVerification::Task {
                task_list_id,
                expected,
            },
        ) => valid_resource_id(task_list_id) && task_body_expected_is_bounded(expected),
        (MutationOperation::EventDelete, PendingVerification::DeleteEvent { calendar_id }) => {
            valid_resource_id(calendar_id)
        }
        (MutationOperation::TaskListDelete, PendingVerification::DeleteTaskList) => true,
        (MutationOperation::TaskDelete, PendingVerification::DeleteTask { task_list_id }) => {
            valid_resource_id(task_list_id)
        }
        (
            MutationOperation::TaskDelete,
            PendingVerification::DeleteCompletedTask {
                task_list_id,
                expected_parent,
            },
        ) => {
            valid_resource_id(task_list_id)
                && expected_parent.as_deref().is_none_or(valid_resource_id)
                && record.resource_id.as_deref().is_some_and(valid_resource_id)
        }
        (
            MutationOperation::TaskMove,
            PendingVerification::MoveTask {
                source_task_list_id,
                source_task_id,
                destination_task_list_id,
                expected,
            },
        ) => {
            valid_resource_id(source_task_list_id)
                && valid_resource_id(source_task_id)
                && valid_resource_id(destination_task_list_id)
                && source_task_list_id != destination_task_list_id
                && task_carry_expected_is_bounded(expected)
        }
        (
            MutationOperation::TaskReorder,
            PendingVerification::ReorderTask {
                task_list_id,
                task_id,
                expected,
                previous_sibling_id,
            },
        ) => {
            valid_resource_id(task_list_id)
                && valid_resource_id(task_id)
                && previous_sibling_id.as_deref().is_none_or(valid_resource_id)
                && task_order_expected_is_bounded(expected)
        }
        _ => false,
    };
    let completed_delete_group_matches = match &record.related_completed_deletes {
        None => true,
        Some(related) => {
            let mut identities = HashSet::new();
            let primary_valid = match &record.verification {
                PendingVerification::DeleteCompletedTask {
                    task_list_id,
                    expected_parent,
                } => {
                    record.resource_id.as_deref().is_some_and(valid_resource_id)
                        && valid_resource_id(task_list_id)
                        && expected_parent.as_deref().is_none_or(valid_resource_id)
                        && identities.insert((
                            task_list_id.as_str(),
                            record.resource_id.as_deref().unwrap_or_default(),
                        ))
                }
                _ => false,
            };
            !related.is_empty()
                && related.len() <= 3
                && primary_valid
                && related.iter().all(|item| {
                    valid_resource_id(&item.task_list_id)
                        && valid_resource_id(&item.task_id)
                        && item
                            .expected_parent
                            .as_deref()
                            .is_none_or(valid_resource_id)
                        && identities.insert((item.task_list_id.as_str(), item.task_id.as_str()))
                })
        }
    };
    if shape_matches
        && completed_delete_group_matches
        && serde_json::to_vec(record).is_ok_and(|bytes| (bytes.len() as u64) <= JOURNAL_LIMIT)
    {
        Ok(())
    } else {
        Err(GoogleMutationError::JournalCorrupt)
    }
}

fn event_expected_is_bounded(expected: &EventExpected) -> bool {
    expected
        .summary
        .as_deref()
        .is_none_or(|value| value.len() <= 16 * 1024)
        && [&expected.start, &expected.end]
            .into_iter()
            .all(|field| match field {
                Some(EventTimeExpected::Timed { time_zone, .. }) => {
                    time_zone.as_deref().is_none_or(|zone| zone.len() <= 256)
                }
                _ => true,
            })
}

fn task_body_expected_is_bounded(expected: &TaskBodyExpected) -> bool {
    expected
        .title
        .as_deref()
        .is_none_or(|value| value.len() <= 16 * 1024)
        && expected
            .notes
            .as_deref()
            .is_none_or(|value| value.len() <= 16 * 1024)
}

fn task_carry_expected_is_bounded(expected: &TaskCarryExpected) -> bool {
    expected.title.len() <= 16 * 1024
        && expected
            .notes
            .as_deref()
            .is_none_or(|value| value.len() <= 16 * 1024)
}

fn task_order_expected_is_bounded(expected: &TaskOrderExpected) -> bool {
    expected.title.len() <= 16 * 1024
        && expected
            .notes
            .as_deref()
            .is_none_or(|value| value.len() <= 16 * 1024)
        && expected.parent.as_deref().is_none_or(valid_resource_id)
}

fn valid_attempt_id(value: &str) -> bool {
    value.len() == 16 + 1 + 8 + 1 + 16
        && value.bytes().enumerate().all(|(index, byte)| {
            if index == 16 || index == 25 {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn valid_resource_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 4096
}

fn is_account_namespace(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A live mutation service bound to one account namespace. It has no demo
/// mode; synthetic demo work uses [`DemoMutationService`] below.
pub struct GoogleMutationService<'a> {
    executor: &'a dyn GoogleRequestExecutor,
    clock: &'a dyn RunnerClock,
    journal: &'a dyn MutationJournalStore,
    verified_task_move_hook: Option<&'a dyn VerifiedTaskMoveHook>,
    namespace: String,
}

impl fmt::Debug for GoogleMutationService<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleMutationService")
            .field("account_namespace", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl<'a> GoogleMutationService<'a> {
    pub fn new(
        executor: &'a dyn GoogleRequestExecutor,
        clock: &'a dyn RunnerClock,
        journal: &'a dyn MutationJournalStore,
        account_namespace: impl Into<String>,
    ) -> Result<Self, GoogleMutationError> {
        let namespace = account_namespace.into();
        if !is_account_namespace(&namespace) {
            return Err(GoogleMutationError::InvalidInput("account_namespace"));
        }
        Ok(Self {
            executor,
            clock,
            journal,
            verified_task_move_hook: None,
            namespace,
        })
    }

    /// Installs an app-local hook for verified task moves. All callers that do
    /// not install one keep the original mutation and recovery behavior.
    pub fn with_verified_task_move_hook(mut self, hook: &'a dyn VerifiedTaskMoveHook) -> Self {
        self.verified_task_move_hook = Some(hook);
        self
    }

    pub fn create_calendar(
        &self,
        draft: CalendarDraft,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::UserSave)?;
        let summary = draft.summary.trim();
        if summary.is_empty() || draft.time_zone.trim().is_empty() {
            return Err(GoogleMutationError::InvalidInput("calendar_draft"));
        }
        let body = json!({"summary": summary, "timeZone": draft.time_zone});
        let pending = PendingVerification::Calendar {
            expected_summary: summary.to_owned(),
            expected_time_zone: draft.time_zone,
        };
        let request = mutation_request(
            GoogleOperation::CalendarInsert,
            json!({}),
            Some(body),
            authorization,
        )?;
        self.perform(request, MutationOperation::CalendarInsert, None, pending)
    }

    pub fn create_event(
        &self,
        calendar_id: &str,
        draft: EventDraft,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::UserSave)?;
        require_id(calendar_id, "calendar_id")?;
        let calendar = self
            .read_calendar(calendar_id)?
            .ok_or(GoogleMutationError::VerificationFailed)?;
        if calendar.id != calendar_id || !calendar.is_writable() {
            return Err(GoogleMutationError::AuthorizationRequired);
        }
        if draft.summary.trim().is_empty() {
            return Err(GoogleMutationError::InvalidInput("event_summary"));
        }
        let mut body = Map::new();
        body.insert("summary".to_owned(), Value::String(draft.summary));
        add_optional_string(&mut body, "location", draft.location);
        body.insert("start".to_owned(), draft.start.json());
        body.insert("end".to_owned(), draft.end.json());
        let body = Value::Object(body);
        let expected = expected_event_body(&body)?;
        let request = mutation_request(
            GoogleOperation::EventInsert,
            json!({"calendarId":calendar_id,"sendUpdates":"none"}),
            Some(body),
            authorization,
        )?;
        self.perform(
            request,
            MutationOperation::EventInsert,
            None,
            PendingVerification::Event {
                calendar_id: calendar_id.to_owned(),
                expected,
            },
        )
    }

    pub fn patch_event(
        &self,
        identity: &CalendarEventIdentity,
        patch: EventPatch,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::UserSave)?;
        require_id(&identity.calendar_id, "calendar_id")?;
        require_id(&identity.event_id, "event_id")?;
        self.require_writable_nonrecurring_event(identity)?;
        let body = event_patch_body(patch);
        if body.as_object().is_none_or(Map::is_empty) {
            return Err(GoogleMutationError::InvalidInput("event_patch"));
        }
        let expected = expected_event_body(&body)?;
        let request = mutation_request(
            GoogleOperation::EventPatch,
            json!({"calendarId":identity.calendar_id,"eventId":identity.event_id}),
            Some(body),
            authorization,
        )?;
        self.perform(
            request,
            MutationOperation::EventPatch,
            Some(identity.event_id.clone()),
            PendingVerification::Event {
                calendar_id: identity.calendar_id.clone(),
                expected,
            },
        )
    }

    pub fn delete_event(
        &self,
        identity: &CalendarEventIdentity,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::ConfirmedDelete)?;
        require_id(&identity.calendar_id, "calendar_id")?;
        require_id(&identity.event_id, "event_id")?;
        self.require_writable_nonrecurring_event(identity)?;
        let request = mutation_request(
            GoogleOperation::EventDelete,
            json!({"calendarId":identity.calendar_id,"eventId":identity.event_id}),
            None,
            authorization,
        )?;
        self.perform(
            request,
            MutationOperation::EventDelete,
            Some(identity.event_id.clone()),
            PendingVerification::DeleteEvent {
                calendar_id: identity.calendar_id.clone(),
            },
        )
    }

    pub fn create_task_list(
        &self,
        draft: TaskListDraft,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::UserSave)?;
        let title = draft.title.trim();
        if title.is_empty() {
            return Err(GoogleMutationError::InvalidInput("task_list_title"));
        }
        let body = json!({"title":title});
        let request = mutation_request(
            GoogleOperation::TaskListInsert,
            json!({}),
            Some(body),
            authorization,
        )?;
        self.perform(
            request,
            MutationOperation::TaskListInsert,
            None,
            PendingVerification::TaskList {
                expected_title: Some(title.to_owned()),
            },
        )
    }

    pub fn patch_task_list(
        &self,
        task_list_id: &str,
        draft: TaskListDraft,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::UserSave)?;
        require_id(task_list_id, "task_list_id")?;
        let title = draft.title.trim();
        if title.is_empty() {
            return Err(GoogleMutationError::InvalidInput("task_list_title"));
        }
        let request = mutation_request(
            GoogleOperation::TaskListPatch,
            json!({"tasklist":task_list_id}),
            Some(json!({"title":title})),
            authorization,
        )?;
        self.perform(
            request,
            MutationOperation::TaskListPatch,
            Some(task_list_id.to_owned()),
            PendingVerification::TaskList {
                expected_title: Some(title.to_owned()),
            },
        )
    }

    pub fn delete_task_list(
        &self,
        task_list_id: &str,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::ConfirmedDelete)?;
        require_id(task_list_id, "task_list_id")?;
        let request = mutation_request(
            GoogleOperation::TaskListDelete,
            json!({"tasklist":task_list_id}),
            None,
            authorization,
        )?;
        self.perform(
            request,
            MutationOperation::TaskListDelete,
            Some(task_list_id.to_owned()),
            PendingVerification::DeleteTaskList,
        )
    }

    pub fn create_task(
        &self,
        task_list_id: &str,
        draft: TaskDraft,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::UserSave)?;
        require_id(task_list_id, "task_list_id")?;
        let title = draft.title.trim();
        if title.is_empty() {
            return Err(GoogleMutationError::InvalidInput("task_title"));
        }
        let mut body = Map::new();
        body.insert("title".to_owned(), Value::String(title.to_owned()));
        body.insert("status".to_owned(), Value::String("needsAction".to_owned()));
        add_optional_string(&mut body, "notes", draft.notes);
        if let Some(due) = draft.due {
            body.insert("due".to_owned(), Value::String(task_due_wire_value(due)));
        }
        let body = Value::Object(body);
        let expected = task_expected_body(&body)?;
        let request = mutation_request(
            GoogleOperation::TaskInsert,
            json!({"tasklist":task_list_id}),
            Some(body),
            authorization,
        )?;
        self.perform(
            request,
            MutationOperation::TaskInsert,
            None,
            PendingVerification::Task {
                task_list_id: task_list_id.to_owned(),
                expected,
            },
        )
    }

    pub fn patch_task(
        &self,
        identity: &TaskSelectionIdentity,
        patch: TaskPatch,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::UserSave)?;
        require_id(&identity.task_list_id, "task_list_id")?;
        require_id(&identity.task_id, "task_id")?;
        let _current = self
            .read_task(&identity.task_list_id, &identity.task_id)?
            .filter(|task| {
                task.id == identity.task_id
                    && task.task_list_id == identity.task_list_id
                    && !task.deleted
            })
            .ok_or(GoogleMutationError::VerificationFailed)?;
        let mut body = Map::new();
        add_optional_string(
            &mut body,
            "title",
            patch.title.map(|title| title.trim().to_owned()),
        );
        add_optional_string(&mut body, "notes", patch.notes);
        match patch.due {
            MutationDraftValue::Keep => {}
            MutationDraftValue::Set(due) => {
                body.insert("due".to_owned(), Value::String(task_due_wire_value(due)));
            }
            MutationDraftValue::Clear => {
                body.insert("due".to_owned(), Value::Null);
            }
        }
        if body.is_empty() {
            return Err(GoogleMutationError::InvalidInput("task_patch"));
        }
        if body
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(|title| title.is_empty())
        {
            return Err(GoogleMutationError::InvalidInput("task_title"));
        }
        let body = Value::Object(body);
        let expected = task_expected_body(&body)?;
        let request = mutation_request(
            GoogleOperation::TaskPatch,
            json!({"tasklist":identity.task_list_id,"task":identity.task_id}),
            Some(body),
            authorization,
        )?;
        self.perform(
            request,
            MutationOperation::TaskPatch,
            Some(identity.task_id.clone()),
            PendingVerification::Task {
                task_list_id: identity.task_list_id.clone(),
                expected,
            },
        )
    }

    pub fn set_task_completed(
        &self,
        identity: &TaskSelectionIdentity,
        completed: bool,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::UserCompletionToggle)?;
        require_id(&identity.task_list_id, "task_list_id")?;
        require_id(&identity.task_id, "task_id")?;
        let _task = self
            .read_task(&identity.task_list_id, &identity.task_id)?
            .filter(|task| {
                task.id == identity.task_id
                    && task.task_list_id == identity.task_list_id
                    && !task.deleted
            })
            .ok_or(GoogleMutationError::VerificationFailed)?;
        let body = json!({"status":if completed {"completed"} else {"needsAction"}});
        let request = mutation_request(
            GoogleOperation::TaskPatch,
            json!({"tasklist":identity.task_list_id,"task":identity.task_id}),
            Some(body.clone()),
            authorization,
        )?;
        self.perform(
            request,
            MutationOperation::TaskPatch,
            Some(identity.task_id.clone()),
            PendingVerification::Task {
                task_list_id: identity.task_list_id.clone(),
                expected: task_expected_body(&body)?,
            },
        )
    }

    pub fn delete_task(
        &self,
        identity: &TaskSelectionIdentity,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::ConfirmedDelete)?;
        require_id(&identity.task_list_id, "task_list_id")?;
        require_id(&identity.task_id, "task_id")?;
        let request = mutation_request(
            GoogleOperation::TaskDelete,
            json!({"tasklist":identity.task_list_id,"task":identity.task_id}),
            None,
            authorization,
        )?;
        self.perform(
            request,
            MutationOperation::TaskDelete,
            Some(identity.task_id.clone()),
            PendingVerification::DeleteTask {
                task_list_id: identity.task_list_id.clone(),
            },
        )
    }

    pub fn delete_completed_task(
        &self,
        task: &GoogleTask,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::ConfirmedDelete)?;
        if !task.completed || task.deleted {
            return Err(GoogleMutationError::InvalidInput("completed_task"));
        }
        let _current = self
            .read_task(&task.task_list_id, &task.id)?
            .filter(|value| {
                value.id == task.id
                    && value.task_list_id == task.task_list_id
                    && value.completed
                    && !value.deleted
                    && value.parent == task.parent
            })
            .ok_or(GoogleMutationError::VerificationFailed)?;
        self.delete_task(&task.selection_identity(), authorization)
    }

    pub fn move_task(
        &self,
        task: &GoogleTask,
        destination_task_list_id: &str,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::UserSave)?;
        require_id(&task.task_list_id, "task_list_id")?;
        require_id(&task.id, "task_id")?;
        require_id(destination_task_list_id, "destination_task_list_id")?;
        if task.deleted || task.task_list_id == destination_task_list_id {
            return Err(GoogleMutationError::InvalidInput("task_move"));
        }
        let current = self
            .read_task(&task.task_list_id, &task.id)?
            .filter(|value| same_task_for_move(value, task))
            .ok_or(GoogleMutationError::VerificationFailed)?;
        let expected = TaskCarryExpected {
            title: current.title,
            notes: current.notes,
            due: current.due,
            completed: current.completed,
        };
        let request = mutation_request(
            GoogleOperation::TaskMove,
            json!({"tasklist":task.task_list_id,"task":task.id,"destinationTasklist":destination_task_list_id}),
            None,
            authorization,
        )?;
        self.perform(
            request,
            MutationOperation::TaskMove,
            Some(task.id.clone()),
            PendingVerification::MoveTask {
                source_task_list_id: task.task_list_id.clone(),
                source_task_id: task.id.clone(),
                destination_task_list_id: destination_task_list_id.to_owned(),
                expected,
            },
        )
    }

    pub fn reorder_task(
        &self,
        task: &GoogleTask,
        previous_sibling: Option<&GoogleTask>,
        authorization: MutationAuthorization,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::UserSave)?;
        require_id(&task.task_list_id, "task_list_id")?;
        require_id(&task.id, "task_id")?;
        if task.deleted || task.completed || task.parent.as_deref().is_some_and(str::is_empty) {
            return Err(GoogleMutationError::InvalidInput("task_reorder"));
        }
        let current = self
            .read_task(&task.task_list_id, &task.id)?
            .filter(|value| same_task_for_order(value, task) && !value.completed && !value.deleted)
            .ok_or(GoogleMutationError::VerificationFailed)?;
        let previous_id = if let Some(previous) = previous_sibling {
            if previous.id == task.id
                || previous.task_list_id != task.task_list_id
                || previous.parent != task.parent
                || previous.completed
                || previous.deleted
            {
                return Err(GoogleMutationError::InvalidInput("previous_sibling"));
            }
            Some(previous.id.clone())
        } else {
            None
        };
        let mut params = json!({"tasklist":task.task_list_id,"task":task.id});
        if let Some(parent) = &task.parent {
            params["parent"] = Value::String(parent.clone());
        }
        if let Some(previous_id) = &previous_id {
            params["previous"] = Value::String(previous_id.clone());
        }
        let request = mutation_request(GoogleOperation::TaskReorder, params, None, authorization)?;
        self.perform(
            request,
            MutationOperation::TaskReorder,
            Some(task.id.clone()),
            PendingVerification::ReorderTask {
                task_list_id: task.task_list_id.clone(),
                task_id: task.id.clone(),
                expected: TaskOrderExpected {
                    title: current.title,
                    notes: current.notes,
                    due: current.due,
                    completed: current.completed,
                    parent: current.parent,
                },
                previous_sibling_id: previous_id,
            },
        )
    }

    pub fn pending_status(&self) -> Result<Option<PendingMutationStatus>, GoogleMutationError> {
        let mut lease = self.journal.acquire(&self.namespace)?;
        let pending = lease.load(&self.namespace)?;
        Ok(pending.map(|record| PendingMutationStatus {
            operation: record.operation.google(),
            identity_known: record.resource_id.is_some(),
        }))
    }

    /// Performs exact read-only recovery. It never submits or retries a write.
    pub fn recheck_pending(&self) -> Result<GoogleMutationResult, GoogleMutationError> {
        let mut lease = self.journal.acquire(&self.namespace)?;
        let mut record = lease
            .load(&self.namespace)?
            .ok_or(GoogleMutationError::PendingVerification)?;
        if record.resource_id.is_none() && record.operation == MutationOperation::TaskMove {
            record.capture_resource_id(&[])?;
        }
        let result = if matches!(
            &record.verification,
            PendingVerification::DeleteCompletedTask { .. }
        ) {
            GoogleMutationResult::CompletedTasksDeleted(
                self.verify_completed_delete_group(&record)?,
            )
        } else {
            self.verify_pending(&record)?
        };
        self.prepare_verified_task_move(&record, &result)?;
        lease.clear(&self.namespace, &record.attempt_id)?;
        Ok(result)
    }

    fn require_writable_nonrecurring_event(
        &self,
        identity: &CalendarEventIdentity,
    ) -> Result<(), GoogleMutationError> {
        let calendar = self
            .read_calendar(&identity.calendar_id)?
            .filter(|calendar| calendar.id == identity.calendar_id && calendar.is_writable())
            .ok_or(GoogleMutationError::AuthorizationRequired)?;
        let _ = calendar;
        let event = self
            .read_event(identity)?
            .filter(|event| {
                event.id == identity.event_id
                    && event.calendar_id == identity.calendar_id
                    && !event.recurring
            })
            .ok_or(GoogleMutationError::VerificationFailed)?;
        let _ = event;
        Ok(())
    }

    fn perform(
        &self,
        request: GoogleRequest,
        operation: MutationOperation,
        resource_id: Option<String>,
        verification: PendingVerification,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        GoogleRequestBuilder::build(&request)
            .map_err(|error| GoogleMutationError::Runner(GoogleRunnerError::Request(error)))?;
        let mut lease = self.journal.acquire(&self.namespace)?;
        if lease.load(&self.namespace)?.is_some() {
            return Err(GoogleMutationError::PendingVerification);
        }
        let mut pending = PendingMutation::new(
            &self.namespace,
            operation,
            resource_id,
            verification,
            self.clock.wall_now(),
        );
        validate_pending(&pending, &self.namespace)?;
        lease.save(&pending)?;

        let response = match self
            .executor
            .execute(&request, REQUEST_TIMEOUT, RESPONSE_LIMIT, None)
        {
            Ok(response) => response,
            Err(error @ GoogleRunnerError::MutationUnsubmitted(_))
            | Err(error @ GoogleRunnerError::Request(_))
            | Err(error @ GoogleRunnerError::InvalidInvocation) => {
                lease.clear(&self.namespace, &pending.attempt_id)?;
                return Err(
                    if matches!(error, GoogleRunnerError::MutationUnsubmitted(_)) {
                        GoogleMutationError::Unsubmitted
                    } else {
                        GoogleMutationError::Runner(error)
                    },
                );
            }
            Err(GoogleRunnerError::MutationOutcomeUnknown(_)) => {
                return Err(GoogleMutationError::OutcomeUnknown);
            }
            Err(error) => return Err(GoogleMutationError::Runner(error)),
        };

        if response.stdout.len() > RESPONSE_LIMIT {
            return Err(GoogleMutationError::OutcomeUnknown);
        }
        if response.exit_code != 0 {
            let status = safe_api_status(&response).unwrap_or(0);
            if operation.is_delete()
                && let Ok(result) = self.verify_pending(&pending)
            {
                lease.clear(&self.namespace, &pending.attempt_id)?;
                return Ok(result);
            }
            return Err(if status == 0 {
                GoogleMutationError::OutcomeUnknown
            } else {
                GoogleMutationError::ApiStatus(status)
            });
        }

        pending.capture_resource_id(&response.stdout)?;
        lease.save(&pending)?;
        let result = self.verify_pending(&pending)?;
        self.prepare_verified_task_move(&pending, &result)?;
        lease.clear(&self.namespace, &pending.attempt_id)?;
        Ok(result)
    }

    fn prepare_verified_task_move(
        &self,
        pending: &PendingMutation,
        result: &GoogleMutationResult,
    ) -> Result<(), GoogleMutationError> {
        let Some(hook) = self.verified_task_move_hook else {
            return Ok(());
        };
        let (
            PendingVerification::MoveTask {
                source_task_list_id,
                source_task_id,
                destination_task_list_id,
                ..
            },
            GoogleMutationResult::TaskVerified(destination),
        ) = (&pending.verification, result)
        else {
            return Ok(());
        };
        if destination.task_list_id != *destination_task_list_id || destination.deleted {
            return Err(GoogleMutationError::VerificationFailed);
        }
        let source = TaskSelectionIdentity {
            task_list_id: source_task_list_id.clone(),
            task_id: source_task_id.clone(),
        };
        hook.prepare_verified_move(&source, destination)
            .map_err(|_| GoogleMutationError::TaskMoveMetadataUnavailable)
    }

    fn verify_pending(
        &self,
        pending: &PendingMutation,
    ) -> Result<GoogleMutationResult, GoogleMutationError> {
        validate_pending(pending, &self.namespace)?;
        use PendingVerification as Verify;
        match &pending.verification {
            Verify::Calendar {
                expected_summary,
                expected_time_zone,
            } => {
                let id = pending
                    .resource_id
                    .as_deref()
                    .ok_or(GoogleMutationError::UnknownIdentity)?;
                let calendar = self
                    .read_calendar(id)?
                    .filter(|value| value.id == id)
                    .ok_or(GoogleMutationError::VerificationFailed)?;
                if calendar.access_role != "owner"
                    || calendar.title != *expected_summary
                    || calendar.time_zone_id.as_deref() != Some(expected_time_zone.as_str())
                {
                    return Err(GoogleMutationError::VerificationFailed);
                }
                Ok(GoogleMutationResult::CalendarVerified(calendar))
            }
            Verify::Event {
                calendar_id,
                expected,
            } => {
                let id = pending
                    .resource_id
                    .as_deref()
                    .ok_or(GoogleMutationError::UnknownIdentity)?;
                let event = self
                    .read_event(&CalendarEventIdentity {
                        calendar_id: calendar_id.clone(),
                        event_id: id.to_owned(),
                    })?
                    .filter(|value| value.id == id && value.calendar_id == *calendar_id)
                    .ok_or(GoogleMutationError::VerificationFailed)?;
                if !verify_event(&event, expected) {
                    return Err(GoogleMutationError::VerificationFailed);
                }
                Ok(GoogleMutationResult::EventVerified(event))
            }
            Verify::TaskList { expected_title } => {
                let id = pending
                    .resource_id
                    .as_deref()
                    .ok_or(GoogleMutationError::UnknownIdentity)?;
                let list = self
                    .read_task_list(id)?
                    .filter(|value| value.id == id)
                    .ok_or(GoogleMutationError::VerificationFailed)?;
                if expected_title
                    .as_deref()
                    .is_some_and(|title| title != list.title)
                {
                    return Err(GoogleMutationError::VerificationFailed);
                }
                Ok(GoogleMutationResult::TaskListVerified(list))
            }
            Verify::Task {
                task_list_id,
                expected,
            } => {
                let id = pending
                    .resource_id
                    .as_deref()
                    .ok_or(GoogleMutationError::UnknownIdentity)?;
                let task = self
                    .read_task(task_list_id, id)?
                    .filter(|value| value.id == id && value.task_list_id == *task_list_id)
                    .ok_or(GoogleMutationError::VerificationFailed)?;
                if !verify_task_body(&task, expected) {
                    return Err(GoogleMutationError::VerificationFailed);
                }
                Ok(GoogleMutationResult::TaskVerified(task))
            }
            Verify::DeleteEvent { calendar_id } => {
                let id = pending
                    .resource_id
                    .as_deref()
                    .ok_or(GoogleMutationError::UnknownIdentity)?;
                if !self.verify_event_deleted(calendar_id, id)? {
                    return Err(GoogleMutationError::VerificationFailed);
                }
                Ok(GoogleMutationResult::ResourceDeleted)
            }
            Verify::DeleteTaskList => {
                let id = pending
                    .resource_id
                    .as_deref()
                    .ok_or(GoogleMutationError::UnknownIdentity)?;
                if self.read_task_list(id)?.is_some() {
                    return Err(GoogleMutationError::VerificationFailed);
                }
                Ok(GoogleMutationResult::ResourceDeleted)
            }
            Verify::DeleteTask { task_list_id } => {
                let id = pending
                    .resource_id
                    .as_deref()
                    .ok_or(GoogleMutationError::UnknownIdentity)?;
                if !self.verify_task_deleted(task_list_id, id)? {
                    return Err(GoogleMutationError::VerificationFailed);
                }
                Ok(GoogleMutationResult::ResourceDeleted)
            }
            Verify::DeleteCompletedTask { task_list_id, .. } => {
                let id = pending
                    .resource_id
                    .as_deref()
                    .ok_or(GoogleMutationError::UnknownIdentity)?;
                if !self.verify_task_deleted(task_list_id, id)? {
                    return Err(GoogleMutationError::VerificationFailed);
                }
                Ok(GoogleMutationResult::CompletedTasksDeleted(vec![
                    TaskSelectionIdentity {
                        task_list_id: task_list_id.clone(),
                        task_id: id.to_owned(),
                    },
                ]))
            }
            Verify::MoveTask {
                source_task_list_id,
                source_task_id,
                destination_task_list_id,
                expected,
            } => {
                let destination_id = pending.resource_id.as_deref().unwrap_or(source_task_id);
                let moved = self
                    .read_task(destination_task_list_id, destination_id)?
                    .filter(|value| {
                        value.id == destination_id
                            && value.task_list_id == *destination_task_list_id
                            && !value.deleted
                    })
                    .ok_or(GoogleMutationError::VerificationFailed)?;
                if moved.title != expected.title
                    || moved.notes.as_deref().unwrap_or("")
                        != expected.notes.as_deref().unwrap_or("")
                    || moved.due != expected.due
                    || moved.completed != expected.completed
                {
                    return Err(GoogleMutationError::VerificationFailed);
                }
                let remaining = self.read_task(source_task_list_id, source_task_id)?;
                if remaining.as_ref().is_some_and(|task| !task.deleted) {
                    return Err(GoogleMutationError::VerificationFailed);
                }
                Ok(GoogleMutationResult::TaskVerified(moved))
            }
            Verify::ReorderTask {
                task_list_id,
                task_id,
                expected,
                previous_sibling_id,
            } => {
                let tasks = GoogleReadService::new(self.executor, self.clock)
                    .tasks(task_list_id, None)
                    .map_err(GoogleMutationError::Read)?;
                let task = tasks
                    .iter()
                    .find(|value| value.id == *task_id && value.task_list_id == *task_list_id)
                    .filter(|value| {
                        !value.deleted
                            && value.parent == expected.parent
                            && value.completed == expected.completed
                            && value.title == expected.title
                            && value.notes.as_deref().unwrap_or("")
                                == expected.notes.as_deref().unwrap_or("")
                            && value.due == expected.due
                    })
                    .cloned()
                    .ok_or(GoogleMutationError::VerificationFailed)?;
                let siblings = tasks
                    .iter()
                    .filter(|value| {
                        value.task_list_id == *task_list_id
                            && value.parent == expected.parent
                            && !value.deleted
                    })
                    .collect::<Vec<_>>();
                let positions = siblings
                    .iter()
                    .filter_map(|value| value.position.as_deref())
                    .collect::<Vec<_>>();
                if positions.len() != siblings.len()
                    || positions.iter().any(|position| position.is_empty())
                {
                    return Err(GoogleMutationError::VerificationFailed);
                }
                let mut ordered = siblings;
                ordered.sort_by(|left, right| left.position.cmp(&right.position));
                if ordered
                    .windows(2)
                    .any(|pair| pair[0].position == pair[1].position)
                {
                    return Err(GoogleMutationError::VerificationFailed);
                }
                let index = ordered
                    .iter()
                    .position(|value| value.id == *task_id)
                    .ok_or(GoogleMutationError::VerificationFailed)?;
                match previous_sibling_id {
                    Some(previous_id) if index > 0 && ordered[index - 1].id == *previous_id => {}
                    None if index == 0 => {}
                    _ => return Err(GoogleMutationError::VerificationFailed),
                }
                Ok(GoogleMutationResult::TaskVerified(task))
            }
        }
    }

    fn read_calendar(&self, id: &str) -> Result<Option<CalendarInfo>, GoogleMutationError> {
        let request =
            GoogleRequest::new(GoogleOperation::CalendarGet, json!({"calendarId":id}), None);
        self.read_exact(&request, |value| {
            CalendarInfo::decode_api(value).map_err(map_model_error)
        })
    }

    /// Deletes a confirmed completed-task set in independent groups of at most
    /// four. Each group is durably journaled before its writes begin. Exact
    /// preflight skips tasks that changed after the UI confirmation; uncertain
    /// writes retain only unresolved composite identities for read-only recovery.
    pub fn delete_completed_tasks(
        &self,
        tasks: &[GoogleTask],
        authorization: MutationAuthorization,
    ) -> Result<CompletedTaskDeletionOutcome, GoogleMutationError> {
        require_authorization(authorization, MutationAuthorization::ConfirmedDelete)?;
        let mut identities = HashSet::new();
        for task in tasks {
            if !task.completed || task.deleted {
                return Err(GoogleMutationError::InvalidInput("completed_tasks"));
            }
            require_id(&task.task_list_id, "task_list_id")?;
            require_id(&task.id, "task_id")?;
            if task
                .parent
                .as_deref()
                .is_some_and(|parent| !valid_resource_id(parent))
                || !identities.insert(task.selection_identity())
            {
                return Err(GoogleMutationError::InvalidInput("completed_tasks"));
            }
        }

        let mut outcome = CompletedTaskDeletionOutcome::default();
        if tasks.is_empty() {
            return Ok(outcome);
        }

        let mut requests = Vec::with_capacity(tasks.len());
        for task in tasks {
            requests.push(mutation_request(
                GoogleOperation::TaskDelete,
                json!({"tasklist":task.task_list_id,"task":task.id}),
                None,
                authorization,
            )?);
        }

        let mut lease = self.journal.acquire(&self.namespace)?;
        if lease.load(&self.namespace)?.is_some() {
            return Err(GoogleMutationError::PendingVerification);
        }

        let task_parents = tasks
            .iter()
            .map(|task| (task.selection_identity(), task.parent.clone()))
            .collect::<HashMap<_, _>>();
        let mut remaining = tasks.iter().collect::<Vec<_>>();
        while !remaining.is_empty() {
            let mut selected = Vec::new();
            let mut selected_indices = HashSet::new();
            for (index, candidate) in remaining.iter().enumerate() {
                let dependent = selected.iter().any(|other: &&GoogleTask| {
                    task_is_ancestor(candidate, other, &task_parents)
                        || task_is_ancestor(other, candidate, &task_parents)
                });
                if !dependent {
                    selected.push(*candidate);
                    selected_indices.insert(index);
                }
                if selected.len() == 4 {
                    break;
                }
            }
            remaining = remaining
                .into_iter()
                .enumerate()
                .filter_map(|(index, task)| (!selected_indices.contains(&index)).then_some(task))
                .collect();

            let preflight = parallel_map(&selected, |task| {
                self.read_task(&task.task_list_id, &task.id)
            });
            let mut ready: Vec<GoogleTask> = Vec::new();
            for (task, result) in selected.iter().zip(preflight) {
                match result {
                    Ok(Ok(Some(current)))
                        if current.id == task.id
                            && current.task_list_id == task.task_list_id
                            && current.completed
                            && !current.deleted
                            && current.parent == task.parent =>
                    {
                        ready.push((**task).clone());
                    }
                    Ok(Ok(_)) => outcome.skipped += 1,
                    Ok(Err(error)) => {
                        outcome.failure = Some(error);
                        return Ok(outcome);
                    }
                    Err(_) => {
                        outcome.failure = Some(GoogleMutationError::OutcomeUnknown);
                        return Ok(outcome);
                    }
                }
            }
            if ready.is_empty() {
                continue;
            }

            let mut pending =
                completed_delete_pending(&self.namespace, &ready, self.clock.wall_now());
            validate_pending(&pending, &self.namespace)?;
            lease.save(&pending)?;

            let writes = parallel_map(&ready, |task| {
                let index = tasks
                    .iter()
                    .position(|candidate| {
                        candidate.selection_identity() == task.selection_identity()
                    })
                    .expect("ready task originated in input");
                self.submit_completed_delete(&requests[index], task)
            });
            let mut unresolved = Vec::new();
            let mut verified_in_window = Vec::new();
            for (task, result) in ready.iter().zip(writes) {
                match result {
                    Ok(Ok(())) => verified_in_window.push(task.selection_identity()),
                    Ok(Err(GoogleMutationError::Unsubmitted)) => {
                        if outcome.failure.is_none() {
                            outcome.failure = Some(GoogleMutationError::Unsubmitted);
                        }
                    }
                    Ok(Err(error)) => {
                        unresolved.push(task.clone());
                        if outcome.failure.is_none() {
                            outcome.failure = Some(error);
                        }
                    }
                    Err(_) => {
                        unresolved.push(task.clone());
                        if outcome.failure.is_none() {
                            outcome.failure = Some(GoogleMutationError::OutcomeUnknown);
                        }
                    }
                }
            }

            if unresolved.is_empty() {
                if let Err(error) = lease.clear(&self.namespace, &pending.attempt_id) {
                    outcome.failure = Some(error);
                    outcome.unresolved = ready.iter().map(GoogleTask::selection_identity).collect();
                    break;
                }
                outcome.verified.extend(verified_in_window);
            } else {
                retain_completed_delete_group(&mut pending, &unresolved);
                validate_pending(&pending, &self.namespace)?;
                if let Err(error) = lease.save(&pending) {
                    outcome.failure = Some(error);
                    outcome.unresolved = ready.iter().map(GoogleTask::selection_identity).collect();
                    break;
                }
                outcome.verified.extend(verified_in_window);
                outcome.unresolved = unresolved
                    .iter()
                    .map(GoogleTask::selection_identity)
                    .collect();
            }
            if outcome.failure.is_some() {
                break;
            }
        }
        Ok(outcome)
    }

    fn submit_completed_delete(
        &self,
        request: &GoogleRequest,
        task: &GoogleTask,
    ) -> Result<(), GoogleMutationError> {
        match self
            .executor
            .execute(request, REQUEST_TIMEOUT, RESPONSE_LIMIT, None)
        {
            Ok(_response) => {}
            Err(GoogleRunnerError::MutationUnsubmitted(_))
            | Err(GoogleRunnerError::Request(_))
            | Err(GoogleRunnerError::InvalidInvocation) => {
                return Err(GoogleMutationError::Unsubmitted);
            }
            Err(GoogleRunnerError::MutationOutcomeUnknown(_)) => {
                return Err(GoogleMutationError::OutcomeUnknown);
            }
            Err(error) => return Err(GoogleMutationError::Runner(error)),
        }
        if self.verify_task_deleted(&task.task_list_id, &task.id)? {
            Ok(())
        } else {
            Err(GoogleMutationError::VerificationFailed)
        }
    }

    fn verify_completed_delete_group(
        &self,
        pending: &PendingMutation,
    ) -> Result<Vec<TaskSelectionIdentity>, GoogleMutationError> {
        let PendingVerification::DeleteCompletedTask {
            task_list_id,
            expected_parent,
        } = &pending.verification
        else {
            return Err(GoogleMutationError::JournalCorrupt);
        };
        let task_id = pending
            .resource_id
            .as_deref()
            .ok_or(GoogleMutationError::UnknownIdentity)?;
        let mut entries = vec![PendingCompletedDelete {
            task_list_id: task_list_id.clone(),
            task_id: task_id.to_owned(),
            expected_parent: expected_parent.clone(),
        }];
        entries.extend(
            pending
                .related_completed_deletes
                .clone()
                .unwrap_or_default(),
        );

        let mut verified = Vec::with_capacity(entries.len());
        for entry in entries {
            if !self.verify_task_deleted(&entry.task_list_id, &entry.task_id)? {
                return Err(GoogleMutationError::VerificationFailed);
            }
            verified.push(entry.identity());
        }
        Ok(verified)
    }

    fn verify_event_deleted(
        &self,
        calendar_id: &str,
        event_id: &str,
    ) -> Result<bool, GoogleMutationError> {
        let request = GoogleRequest::new(
            GoogleOperation::EventGet,
            json!({"calendarId":calendar_id,"eventId":event_id}),
            None,
        );
        // Calendar events.get returns cancelled tombstones even after a
        // successful DELETE. Google guarantees only the ID on deleted events.
        self.verify_exact_deletion(&request, event_id, "calendar#event", |object| {
            object.get("status").and_then(Value::as_str) == Some("cancelled")
                // A cancelled exception from a live recurrence is not a
                // deleted standalone event; this workflow never deletes one.
                && !object.contains_key("recurringEventId")
                && !object.contains_key("originalStartTime")
        })
    }

    fn read_event(
        &self,
        identity: &CalendarEventIdentity,
    ) -> Result<Option<CalendarEvent>, GoogleMutationError> {
        let request = GoogleRequest::new(
            GoogleOperation::EventGet,
            json!({"calendarId":identity.calendar_id,"eventId":identity.event_id}),
            None,
        );
        self.read_exact(&request, |value| {
            CalendarEvent::decode_api(value, &identity.calendar_id).map_err(map_model_error)
        })
    }

    fn read_task_list(&self, id: &str) -> Result<Option<TaskList>, GoogleMutationError> {
        let request =
            GoogleRequest::new(GoogleOperation::TaskListGet, json!({"tasklist":id}), None);
        self.read_exact(&request, |value| {
            TaskList::decode_api(value).map_err(map_model_error)
        })
    }

    fn verify_task_deleted(
        &self,
        list_id: &str,
        task_id: &str,
    ) -> Result<bool, GoogleMutationError> {
        // Unlike a normal task read, the exact list/task endpoint may still
        // return a tombstone without a title. Its boolean deletion flag and
        // matching ID, or a 404 on that exact endpoint, prove absence.
        let request = GoogleRequest::new(
            GoogleOperation::TaskGet,
            json!({"tasklist":list_id,"task":task_id}),
            None,
        );
        self.verify_exact_deletion(&request, task_id, "tasks#task", |object| {
            object.get("deleted").and_then(Value::as_bool) == Some(true)
        })
    }

    fn verify_exact_deletion(
        &self,
        request: &GoogleRequest,
        resource_id: &str,
        resource_kind: &str,
        is_tombstone: impl FnOnce(&Map<String, Value>) -> bool,
    ) -> Result<bool, GoogleMutationError> {
        let deleted = self.read_exact(request, |value| {
            let object = value
                .as_object()
                .ok_or(GoogleMutationError::InvalidResponse(
                    "deletion_readback_shape",
                ))?;
            if object.get("id").and_then(Value::as_str) != Some(resource_id)
                || object
                    .get("kind")
                    .is_some_and(|kind| kind.as_str() != Some(resource_kind))
            {
                return Err(GoogleMutationError::InvalidResponse(
                    "deletion_readback_identity",
                ));
            }
            Ok(is_tombstone(object))
        })?;
        Ok(deleted.unwrap_or(true))
    }

    fn read_task(
        &self,
        list_id: &str,
        task_id: &str,
    ) -> Result<Option<GoogleTask>, GoogleMutationError> {
        let request = GoogleRequest::new(
            GoogleOperation::TaskGet,
            json!({"tasklist":list_id,"task":task_id}),
            None,
        );
        self.read_exact(&request, |value| {
            GoogleTask::decode_api(value, list_id).map_err(map_model_error)
        })
    }

    fn read_exact<T>(
        &self,
        request: &GoogleRequest,
        decode: impl FnOnce(&Value) -> Result<T, GoogleMutationError>,
    ) -> Result<Option<T>, GoogleMutationError> {
        let response = self
            .executor
            .execute(request, REQUEST_TIMEOUT, RESPONSE_LIMIT, None)
            .map_err(GoogleMutationError::Runner)?;
        if response.exit_code != 0 {
            return match safe_api_status(&response) {
                Some(404) => Ok(None),
                Some(status) => Err(GoogleMutationError::ApiStatus(status)),
                None => Err(GoogleMutationError::OutcomeUnknown),
            };
        }
        if response.stdout.len() > RESPONSE_LIMIT {
            return Err(GoogleMutationError::InvalidResponse("response_too_large"));
        }
        let value: Value = serde_json::from_slice(&response.stdout)
            .map_err(|_| GoogleMutationError::InvalidResponse("json"))?;
        decode(&value).map(Some)
    }
}

fn parallel_map<T: Sync, R: Send>(
    items: &[T],
    function: impl Fn(&T) -> R + Sync,
) -> Vec<Result<R, Box<dyn std::any::Any + Send>>> {
    thread::scope(|scope| {
        let function = &function;
        let handles = items
            .iter()
            .map(|item| scope.spawn(move || function(item)))
            .collect::<Vec<_>>();
        handles.into_iter().map(|handle| handle.join()).collect()
    })
}

fn task_is_ancestor(
    ancestor: &GoogleTask,
    task: &GoogleTask,
    parents: &HashMap<TaskSelectionIdentity, Option<String>>,
) -> bool {
    if ancestor.task_list_id != task.task_list_id {
        return false;
    }
    let mut parent_id = task.parent.as_deref();
    let mut visited = HashSet::new();
    while let Some(current_parent) = parent_id {
        if current_parent == ancestor.id {
            return true;
        }
        let identity = TaskSelectionIdentity {
            task_list_id: task.task_list_id.clone(),
            task_id: current_parent.to_owned(),
        };
        if !visited.insert(identity.clone()) {
            return false;
        }
        parent_id = parents.get(&identity).and_then(Option::as_deref);
    }
    false
}

fn pending_completed_delete(task: &GoogleTask) -> PendingCompletedDelete {
    PendingCompletedDelete {
        task_list_id: task.task_list_id.clone(),
        task_id: task.id.clone(),
        expected_parent: task.parent.clone(),
    }
}

fn completed_delete_pending(
    namespace: &str,
    tasks: &[GoogleTask],
    now: SystemTime,
) -> PendingMutation {
    let first = &tasks[0];
    let mut record = PendingMutation::new(
        namespace,
        MutationOperation::TaskDelete,
        Some(first.id.clone()),
        PendingVerification::DeleteCompletedTask {
            task_list_id: first.task_list_id.clone(),
            expected_parent: first.parent.clone(),
        },
        now,
    );
    if tasks.len() > 1 {
        record.related_completed_deletes =
            Some(tasks[1..].iter().map(pending_completed_delete).collect());
    }
    record
}

fn retain_completed_delete_group(record: &mut PendingMutation, unresolved: &[GoogleTask]) {
    let first = &unresolved[0];
    record.resource_id = Some(first.id.clone());
    record.verification = PendingVerification::DeleteCompletedTask {
        task_list_id: first.task_list_id.clone(),
        expected_parent: first.parent.clone(),
    };
    record.related_completed_deletes = (unresolved.len() > 1).then(|| {
        unresolved[1..]
            .iter()
            .map(pending_completed_delete)
            .collect()
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingMutationStatus {
    pub operation: GoogleOperation,
    pub identity_known: bool,
}

fn require_authorization(
    actual: MutationAuthorization,
    expected: MutationAuthorization,
) -> Result<(), GoogleMutationError> {
    if actual == expected {
        Ok(())
    } else {
        Err(GoogleMutationError::AuthorizationRequired)
    }
}

fn require_id(value: &str, field: &'static str) -> Result<(), GoogleMutationError> {
    if valid_resource_id(value) {
        Ok(())
    } else {
        Err(GoogleMutationError::InvalidInput(field))
    }
}

fn mutation_request(
    operation: GoogleOperation,
    params: Value,
    body: Option<Value>,
    authorization: MutationAuthorization,
) -> Result<GoogleRequest, GoogleMutationError> {
    let request = GoogleRequest::authorized(operation, params, body, authorization);
    GoogleRequestBuilder::build(&request)
        .map_err(|error| GoogleMutationError::Runner(GoogleRunnerError::Request(error)))?;
    Ok(request)
}

fn mutation_diagnostic_outcome(error: &GoogleMutationError) -> MutationDiagnosticOutcome {
    match error {
        GoogleMutationError::PendingVerification
        | GoogleMutationError::OutcomeUnknown
        | GoogleMutationError::UnknownIdentity
        | GoogleMutationError::JournalUnavailable
        | GoogleMutationError::InvalidResponse(_) => MutationDiagnosticOutcome::PendingVerification,
        GoogleMutationError::Unsubmitted
        | GoogleMutationError::AuthorizationRequired
        | GoogleMutationError::InvalidInput(_) => MutationDiagnosticOutcome::Rejected,
        GoogleMutationError::Runner(GoogleRunnerError::ReadCancelled)
        | GoogleMutationError::Runner(GoogleRunnerError::Http(
            crate::google_runner::HttpFailure::Cancelled,
        ))
        | GoogleMutationError::Runner(GoogleRunnerError::Token(
            crate::google_runner::TokenFailure::Cancelled,
        )) => MutationDiagnosticOutcome::Cancelled,
        GoogleMutationError::Runner(GoogleRunnerError::DeadlineExceeded)
        | GoogleMutationError::Runner(GoogleRunnerError::Http(
            crate::google_runner::HttpFailure::TimedOut,
        ))
        | GoogleMutationError::Runner(GoogleRunnerError::Token(
            crate::google_runner::TokenFailure::TimedOut,
        )) => MutationDiagnosticOutcome::Timeout,
        GoogleMutationError::Runner(GoogleRunnerError::ResponseTooLarge)
        | GoogleMutationError::Runner(GoogleRunnerError::Http(
            crate::google_runner::HttpFailure::OutputTooLarge,
        )) => MutationDiagnosticOutcome::InvalidResponse,
        GoogleMutationError::Runner(GoogleRunnerError::MutationOutcomeUnknown(_)) => {
            MutationDiagnosticOutcome::PendingVerification
        }
        GoogleMutationError::Runner(GoogleRunnerError::MutationUnsubmitted(_))
        | GoogleMutationError::Runner(GoogleRunnerError::Request(_))
        | GoogleMutationError::Runner(GoogleRunnerError::InvalidInvocation) => {
            MutationDiagnosticOutcome::Rejected
        }
        GoogleMutationError::ApiStatus(_)
        | GoogleMutationError::VerificationFailed
        | GoogleMutationError::JournalBusy
        | GoogleMutationError::JournalCorrupt
        | GoogleMutationError::TaskMoveMetadataUnavailable
        | GoogleMutationError::Runner(_)
        | GoogleMutationError::Read(_) => MutationDiagnosticOutcome::Failure,
    }
}

fn add_optional_string(object: &mut Map<String, Value>, key: &str, value: Option<String>) {
    if let Some(value) = value {
        object.insert(key.to_owned(), Value::String(value));
    }
}

fn event_patch_body(patch: EventPatch) -> Value {
    let mut body = Map::new();
    add_optional_string(&mut body, "summary", patch.summary);
    add_optional_string(&mut body, "location", patch.location);
    if let Some(start) = patch.start {
        body.insert("start".to_owned(), start.json());
    }
    if let Some(end) = patch.end {
        body.insert("end".to_owned(), end.json());
    }
    Value::Object(body)
}

fn expected_event_body(body: &Value) -> Result<EventExpected, GoogleMutationError> {
    let object = body
        .as_object()
        .ok_or(GoogleMutationError::InvalidInput("event_body"))?;
    Ok(EventExpected {
        summary: object
            .get("summary")
            .and_then(Value::as_str)
            .map(str::to_owned),
        location: object
            .get("location")
            .and_then(Value::as_str)
            .map(str::to_owned),
        start: object.get("start").map(event_time_expected).transpose()?,
        end: object.get("end").map(event_time_expected).transpose()?,
    })
}

fn event_time_expected(value: &Value) -> Result<EventTimeExpected, GoogleMutationError> {
    let object = value
        .as_object()
        .ok_or(GoogleMutationError::InvalidInput("event_time"))?;
    if let Some(date) = object.get("date").and_then(Value::as_str) {
        return Ok(EventTimeExpected::AllDay {
            date: DateOnly::parse(date)
                .map_err(|_| GoogleMutationError::InvalidInput("event_date"))?,
        });
    }
    let raw = object
        .get("dateTime")
        .and_then(Value::as_str)
        .ok_or(GoogleMutationError::InvalidInput("event_date_time"))?;
    let instant = DateTime::parse_from_rfc3339(raw)
        .map_err(|_| GoogleMutationError::InvalidInput("event_date_time"))?;
    Ok(EventTimeExpected::Timed {
        instant,
        time_zone: object
            .get("timeZone")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn task_due_wire_value(due: DateOnly) -> String {
    format!("{due}T00:00:00.000Z")
}

fn task_expected_body(body: &Value) -> Result<TaskBodyExpected, GoogleMutationError> {
    let object = body
        .as_object()
        .ok_or(GoogleMutationError::InvalidInput("task_body"))?;
    let due = match object.get("due") {
        None => DueExpectation::Ignore,
        Some(Value::Null) => DueExpectation::Absent,
        Some(Value::String(raw)) => {
            let date = raw
                .get(..10)
                .and_then(|prefix| DateOnly::parse(prefix).ok())
                .ok_or(GoogleMutationError::InvalidInput("task_due"))?;
            DueExpectation::Exact(date)
        }
        _ => return Err(GoogleMutationError::InvalidInput("task_due")),
    };
    Ok(TaskBodyExpected {
        title: object
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned),
        notes: object
            .get("notes")
            .and_then(Value::as_str)
            .map(str::to_owned),
        due,
        completed: object
            .get("status")
            .and_then(Value::as_str)
            .map(|status| status == "completed"),
    })
}

fn verify_event(event: &CalendarEvent, expected: &EventExpected) -> bool {
    expected
        .summary
        .as_deref()
        .is_none_or(|summary| summary == event.title)
        && expected
            .location
            .as_deref()
            .is_none_or(|location| event.location.as_deref().unwrap_or("") == location.trim())
        && expected
            .start
            .as_ref()
            .is_none_or(|value| verify_event_time(&event.start, value))
        && expected
            .end
            .as_ref()
            .is_none_or(|value| verify_event_time(&event.end, value))
}

fn verify_event_time(actual: &EventTime, expected: &EventTimeExpected) -> bool {
    match expected {
        EventTimeExpected::AllDay { date } => {
            actual.is_all_day() && actual.date_only == Some(*date)
        }
        EventTimeExpected::Timed { instant, time_zone } => {
            actual
                .instant
                .as_ref()
                .is_some_and(|actual| actual == instant)
                && time_zone
                    .as_deref()
                    .is_none_or(|zone| actual.time_zone_id.as_deref() == Some(zone))
        }
    }
}

fn verify_task_body(task: &GoogleTask, expected: &TaskBodyExpected) -> bool {
    expected
        .title
        .as_deref()
        .is_none_or(|title| title == task.title)
        && expected
            .notes
            .as_deref()
            .is_none_or(|notes| notes == task.notes.as_deref().unwrap_or(""))
        && match &expected.due {
            DueExpectation::Ignore => true,
            DueExpectation::Exact(date) => task.due == Some(*date),
            DueExpectation::Absent => task.due.is_none(),
        }
        && expected
            .completed
            .is_none_or(|completed| completed == task.completed)
}

fn same_task_for_move(current: &GoogleTask, expected: &GoogleTask) -> bool {
    current.id == expected.id
        && current.task_list_id == expected.task_list_id
        && !current.deleted
        && current.title == expected.title
        && current.notes.as_deref().unwrap_or("") == expected.notes.as_deref().unwrap_or("")
        && current.due == expected.due
        && current.completed == expected.completed
}

fn same_task_for_order(current: &GoogleTask, expected: &GoogleTask) -> bool {
    same_task_for_move(current, expected) && current.parent == expected.parent
}

fn map_model_error(_error: ModelError) -> GoogleMutationError {
    GoogleMutationError::InvalidResponse("model")
}

fn safe_api_status(response: &ProcessResult) -> Option<u16> {
    serde_json::from_slice::<Value>(&response.stderr)
        .ok()?
        .get("error")?
        .get("code")?
        .as_u64()
        .and_then(|code| u16::try_from(code).ok())
        .filter(|code| (100..=599).contains(code))
}

/// A deterministic synthetic-only mutation boundary for demo workspaces.
/// It intentionally accepts neither an executor nor a persistent journal.
#[derive(Clone, PartialEq, Eq)]
pub enum DemoMutationIntent {
    CreateTaskList {
        title: String,
    },
    CreateTask {
        task_list_id: String,
        title: String,
    },
    SetTaskCompleted {
        task_id: String,
        completed: bool,
    },
    DeleteCompletedTasks {
        identities: Vec<TaskSelectionIdentity>,
    },
}

impl fmt::Debug for DemoMutationIntent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CreateTaskList { .. } => formatter.write_str("CreateTaskList([REDACTED])"),
            Self::CreateTask { .. } => formatter.write_str("CreateTask([REDACTED])"),
            Self::SetTaskCompleted { completed, .. } => formatter
                .debug_struct("SetTaskCompleted")
                .field("completed", completed)
                .finish_non_exhaustive(),
            Self::DeleteCompletedTasks { identities } => formatter
                .debug_struct("DeleteCompletedTasks")
                .field("count", &identities.len())
                .finish_non_exhaustive(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemoMutationError {
    InvalidInput,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DemoTaskSnapshot {
    pub id: String,
    pub task_list_id: String,
    pub title: String,
    pub completed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DemoMutationSnapshot {
    pub task_list_ids: Vec<String>,
    pub tasks: Vec<DemoTaskSnapshot>,
}

#[derive(Default)]
struct DemoWorkspace {
    next_id: u64,
    task_lists: HashMap<String, String>,
    tasks: HashMap<String, DemoTaskSnapshot>,
}

/// Synthetic in-memory demo mutation service. It has no executor, token
/// provider, account namespace, or durable journal in its type or state.
#[derive(Default)]
pub struct DemoMutationService {
    workspace: Mutex<DemoWorkspace>,
}

impl DemoMutationService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply(&self, intent: DemoMutationIntent) -> Result<(), DemoMutationError> {
        let mut workspace = self
            .workspace
            .lock()
            .map_err(|_| DemoMutationError::Unavailable)?;
        match intent {
            DemoMutationIntent::CreateTaskList { title } => {
                if title.trim().is_empty() {
                    return Err(DemoMutationError::InvalidInput);
                }
                workspace.next_id += 1;
                let id = format!("demo-list-{}", workspace.next_id);
                workspace.task_lists.insert(id, title);
            }
            DemoMutationIntent::CreateTask {
                task_list_id,
                title,
            } => {
                if title.trim().is_empty() || !workspace.task_lists.contains_key(&task_list_id) {
                    return Err(DemoMutationError::InvalidInput);
                }
                workspace.next_id += 1;
                let id = format!("demo-task-{}", workspace.next_id);
                workspace.tasks.insert(
                    id.clone(),
                    DemoTaskSnapshot {
                        id,
                        task_list_id,
                        title,
                        completed: false,
                    },
                );
            }
            DemoMutationIntent::SetTaskCompleted { task_id, completed } => {
                let task = workspace
                    .tasks
                    .get_mut(&task_id)
                    .ok_or(DemoMutationError::InvalidInput)?;
                task.completed = completed;
            }
            DemoMutationIntent::DeleteCompletedTasks { identities } => {
                let identities = identities.into_iter().collect::<HashSet<_>>();
                workspace.tasks.retain(|_, task| {
                    !task.completed
                        || !identities.contains(&TaskSelectionIdentity {
                            task_list_id: task.task_list_id.clone(),
                            task_id: task.id.clone(),
                        })
                });
            }
        }
        Ok(())
    }

    pub fn snapshot(&self) -> Result<DemoMutationSnapshot, DemoMutationError> {
        let workspace = self
            .workspace
            .lock()
            .map_err(|_| DemoMutationError::Unavailable)?;
        let mut task_list_ids = workspace.task_lists.keys().cloned().collect::<Vec<_>>();
        task_list_ids.sort();
        let mut tasks = workspace.tasks.values().cloned().collect::<Vec<_>>();
        tasks.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(DemoMutationSnapshot {
            task_list_ids,
            tasks,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DemoMutationIntent, DemoMutationService, EventDraft, EventPatch, EventTimeDraft,
        FileMutationJournalStore, GoogleMutationError, GoogleMutationResult, GoogleMutationService,
        MemoryMutationJournalStore, MutationAuthorization, MutationDiagnosticOutcome,
        MutationDraftValue, MutationJournalLease, MutationJournalStore, MutationOperation,
        PendingMutation, PendingMutationStatus, PendingVerification, TaskListDraft, TaskPatch,
        VerifiedTaskMoveHook, VerifiedTaskMoveHookError, is_account_namespace, valid_attempt_id,
    };
    use crate::domain::{CalendarEventIdentity, GoogleTask, TaskSelectionIdentity};
    use crate::google_request::{GoogleOperation, GoogleRequest, GoogleRequestBuilder};
    use crate::google_runner::{
        GoogleRunnerError, ProcessResult, ReadCancellation, RunnerClock, UnknownOutcomeReason,
        UnsubmittedReason,
    };
    use crate::google_service::GoogleRequestExecutor;
    use chrono::{DateTime, FixedOffset};
    use serde_json::{Value, json};
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::fs;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    const NAMESPACE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[derive(Default)]
    struct FakeClock;

    impl RunnerClock for FakeClock {
        fn monotonic_now(&self) -> Instant {
            Instant::now()
        }

        fn wall_now(&self) -> SystemTime {
            UNIX_EPOCH + Duration::from_secs(1_800_000_000)
        }

        fn sleep(&self, _duration: Duration) {}
    }

    enum Planned {
        Response(ProcessResult),
        Error(GoogleRunnerError),
    }

    struct FakeExecutor {
        plans: Mutex<VecDeque<Planned>>,
        operations: Mutex<Vec<GoogleOperation>>,
        bodies: Mutex<Vec<Option<Value>>>,
        urls: Mutex<Vec<String>>,
    }

    impl FakeExecutor {
        fn new(plans: impl IntoIterator<Item = Planned>) -> Self {
            Self {
                plans: Mutex::new(plans.into_iter().collect()),
                operations: Mutex::new(Vec::new()),
                bodies: Mutex::new(Vec::new()),
                urls: Mutex::new(Vec::new()),
            }
        }

        fn operations(&self) -> Vec<GoogleOperation> {
            self.operations.lock().unwrap().clone()
        }

        fn bodies(&self) -> Vec<Option<Value>> {
            self.bodies.lock().unwrap().clone()
        }

        fn urls(&self) -> Vec<String> {
            self.urls.lock().unwrap().clone()
        }
    }

    impl GoogleRequestExecutor for FakeExecutor {
        fn execute(
            &self,
            request: &GoogleRequest,
            _timeout: Duration,
            _output_limit: usize,
            cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<ProcessResult, GoogleRunnerError> {
            assert!(cancellation.is_none());
            let built = GoogleRequestBuilder::build(request).map_err(GoogleRunnerError::Request)?;
            let body = built
                .body
                .as_deref()
                .map(serde_json::from_slice)
                .transpose()
                .unwrap();
            self.operations.lock().unwrap().push(request.operation());
            self.bodies.lock().unwrap().push(body);
            self.urls.lock().unwrap().push(built.url);
            match self
                .plans
                .lock()
                .unwrap()
                .pop_front()
                .expect("synthetic response exists")
            {
                Planned::Response(response) => Ok(response),
                Planned::Error(error) => Err(error),
            }
        }
    }

    fn response(value: Value) -> Planned {
        Planned::Response(ProcessResult {
            exit_code: 0,
            stdout: serde_json::to_vec(&value).unwrap(),
            stderr: Vec::new(),
        })
    }

    fn status(code: u16) -> Planned {
        Planned::Response(ProcessResult {
            exit_code: 1,
            stdout: Vec::new(),
            stderr: serde_json::to_vec(&json!({"error":{"code":code}})).unwrap(),
        })
    }

    fn timed_event(id: &str, summary: &str) -> Value {
        json!({
            "id": id,
            "summary": summary,
            "start": {"dateTime":"2026-03-08T09:00:00-08:00","timeZone":"America/Los_Angeles"},
            "end": {"dateTime":"2026-03-08T10:00:00-08:00","timeZone":"America/Los_Angeles"}
        })
    }

    fn calendar(role: &str) -> Value {
        json!({"id":"cal-1","summary":"Work","accessRole":role,"timeZone":"America/Los_Angeles"})
    }

    fn task(id: &str, list: &str, title: &str, position: Option<&str>) -> Value {
        let mut value = json!({
            "id":id,
            "title":title,
            "notes":"synthetic notes",
            "status":"needsAction",
            "due":"2026-03-08T00:00:00.000Z"
        });
        if let Some(position) = position {
            value["position"] = Value::String(position.to_owned());
        }
        let _ = list;
        value
    }

    fn live_service<'a>(
        executor: &'a FakeExecutor,
        clock: &'a FakeClock,
        journal: &'a MemoryMutationJournalStore,
    ) -> GoogleMutationService<'a> {
        GoogleMutationService::new(executor, clock, journal, NAMESPACE).unwrap()
    }

    struct ObservedJournal {
        inner: MemoryMutationJournalStore,
        saved: Arc<AtomicBool>,
    }

    struct ObservedJournalLease<'a> {
        inner: Box<dyn MutationJournalLease + 'a>,
        saved: Arc<AtomicBool>,
    }

    impl MutationJournalLease for ObservedJournalLease<'_> {
        fn load(
            &mut self,
            namespace: &str,
        ) -> Result<Option<PendingMutation>, GoogleMutationError> {
            self.inner.load(namespace)
        }

        fn save(&mut self, record: &PendingMutation) -> Result<(), GoogleMutationError> {
            self.inner.save(record)?;
            self.saved.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn clear(&mut self, namespace: &str, attempt_id: &str) -> Result<(), GoogleMutationError> {
            self.inner.clear(namespace, attempt_id)
        }
    }

    impl MutationJournalStore for ObservedJournal {
        fn acquire(
            &self,
            namespace: &str,
        ) -> Result<Box<dyn MutationJournalLease + '_>, GoogleMutationError> {
            Ok(Box::new(ObservedJournalLease {
                inner: self.inner.acquire(namespace)?,
                saved: Arc::clone(&self.saved),
            }))
        }
    }

    struct BatchDeleteExecutor {
        tasks: Mutex<HashMap<TaskSelectionIdentity, Value>>,
        deletes: Mutex<Vec<TaskSelectionIdentity>>,
        maximum_active_deletes: AtomicUsize,
        active_deletes: AtomicUsize,
        delete_barrier: Option<Barrier>,
        uncertain_identity: Option<TaskSelectionIdentity>,
        remove_on_uncertain: bool,
        journal_saved: Arc<AtomicBool>,
        every_delete_had_durable_journal: AtomicBool,
    }

    impl BatchDeleteExecutor {
        fn new(
            tasks: impl IntoIterator<Item = (TaskSelectionIdentity, Value)>,
            delete_barrier: Option<usize>,
            uncertain_identity: Option<TaskSelectionIdentity>,
            remove_on_uncertain: bool,
            journal_saved: Arc<AtomicBool>,
        ) -> Self {
            Self {
                tasks: Mutex::new(tasks.into_iter().collect()),
                deletes: Mutex::new(Vec::new()),
                maximum_active_deletes: AtomicUsize::new(0),
                active_deletes: AtomicUsize::new(0),
                delete_barrier: delete_barrier.map(Barrier::new),
                uncertain_identity,
                remove_on_uncertain,
                journal_saved,
                every_delete_had_durable_journal: AtomicBool::new(true),
            }
        }

        fn remove_task(&self, identity: &TaskSelectionIdentity) {
            self.tasks.lock().unwrap().remove(identity);
        }

        fn operations_deleted(&self) -> Vec<TaskSelectionIdentity> {
            self.deletes.lock().unwrap().clone()
        }

        fn maximum_active(&self) -> usize {
            self.maximum_active_deletes.load(Ordering::SeqCst)
        }
    }

    impl GoogleRequestExecutor for BatchDeleteExecutor {
        fn execute(
            &self,
            request: &GoogleRequest,
            _timeout: Duration,
            _output_limit: usize,
            cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<ProcessResult, GoogleRunnerError> {
            assert!(cancellation.is_none());
            let built = GoogleRequestBuilder::build(request).map_err(GoogleRunnerError::Request)?;
            let segments = built.url.split('/').collect::<Vec<_>>();
            let identity = TaskSelectionIdentity {
                task_list_id: segments[segments.len() - 3].to_owned(),
                task_id: segments[segments.len() - 1].to_owned(),
            };
            match request.operation() {
                GoogleOperation::TaskGet => {
                    let value = self.tasks.lock().unwrap().get(&identity).cloned();
                    Ok(match value {
                        Some(value) => ProcessResult {
                            exit_code: 0,
                            stdout: serde_json::to_vec(&value).unwrap(),
                            stderr: Vec::new(),
                        },
                        None => ProcessResult {
                            exit_code: 1,
                            stdout: Vec::new(),
                            stderr: serde_json::to_vec(&json!({"error":{"code":404}})).unwrap(),
                        },
                    })
                }
                GoogleOperation::TaskDelete => {
                    if !self.journal_saved.load(Ordering::SeqCst) {
                        self.every_delete_had_durable_journal
                            .store(false, Ordering::SeqCst);
                    }
                    self.deletes.lock().unwrap().push(identity.clone());
                    let active = self.active_deletes.fetch_add(1, Ordering::SeqCst) + 1;
                    self.maximum_active_deletes
                        .fetch_max(active, Ordering::SeqCst);
                    if let Some(barrier) = &self.delete_barrier {
                        barrier.wait();
                    }
                    let uncertain = self.uncertain_identity.as_ref() == Some(&identity);
                    if !uncertain || self.remove_on_uncertain {
                        self.tasks.lock().unwrap().remove(&identity);
                    }
                    self.active_deletes.fetch_sub(1, Ordering::SeqCst);
                    if uncertain {
                        Err(GoogleRunnerError::MutationOutcomeUnknown(
                            UnknownOutcomeReason::DeadlineExceeded,
                        ))
                    } else {
                        Ok(ProcessResult {
                            exit_code: 0,
                            stdout: b"{}".to_vec(),
                            stderr: Vec::new(),
                        })
                    }
                }
                _ => panic!("unexpected operation in completed-task delete test"),
            }
        }
    }

    fn completed_task_value(id: &str, list: &str, parent: Option<&str>) -> Value {
        let mut value = task(id, list, "Completed", None);
        value["status"] = Value::String("completed".to_owned());
        if let Some(parent) = parent {
            value["parent"] = Value::String(parent.to_owned());
        }
        value
    }

    fn completed_google_task(id: &str, list: &str, parent: Option<&str>) -> GoogleTask {
        GoogleTask::decode_api(&completed_task_value(id, list, parent), list).unwrap()
    }

    #[test]
    fn live_task_deletes_verify_bare_exact_tombstones() {
        let task = completed_google_task("task", "list", None);
        let marker = json!({"kind":"tasks#task","id":"task","deleted":true});
        let clock = FakeClock;
        let journal = MemoryMutationJournalStore::default();
        let single = FakeExecutor::new([response(json!({})), response(marker.clone())]);
        let service = live_service(&single, &clock, &journal);
        assert_eq!(
            service.delete_task(
                &task.selection_identity(),
                MutationAuthorization::ConfirmedDelete
            ),
            Ok(GoogleMutationResult::ResourceDeleted)
        );
        assert!(service.pending_status().unwrap().is_none());
        assert_eq!(
            single.operations(),
            [GoogleOperation::TaskDelete, GoogleOperation::TaskGet]
        );

        let batch = FakeExecutor::new([
            response(completed_task_value("task", "list", None)),
            response(json!({})),
            response(marker),
        ]);
        let service = live_service(&batch, &clock, &journal);
        let outcome = service
            .delete_completed_tasks(
                std::slice::from_ref(&task),
                MutationAuthorization::ConfirmedDelete,
            )
            .unwrap();
        assert_eq!(outcome.verified, vec![task.selection_identity()]);
        assert!(outcome.failure.is_none() && outcome.unresolved.is_empty());
        assert!(service.pending_status().unwrap().is_none());
        assert_eq!(
            batch.operations(),
            [
                GoogleOperation::TaskGet,
                GoogleOperation::TaskDelete,
                GoogleOperation::TaskGet
            ]
        );
    }

    #[test]
    fn pending_batch_recovery_requires_each_exact_absence_and_never_resubmits_delete() {
        let tasks = [
            completed_google_task("same-task", "list-one", None),
            completed_google_task("same-task", "list-two", None),
            completed_google_task("task-three", "list-one", None),
            completed_google_task("task-four", "list-one", None),
        ];
        let clock = FakeClock;
        let pending = super::completed_delete_pending(NAMESPACE, &tasks, clock.wall_now());
        let journal = MemoryMutationJournalStore::default();
        journal.acquire(NAMESPACE).unwrap().save(&pending).unwrap();
        let marker = json!({"id":"same-task","deleted":true});
        let executor = FakeExecutor::new([
            response(marker.clone()),
            status(404),
            response(json!({"id":"task-three","deleted":true})),
            response(json!({"id":"task-four","deleted":true})),
        ]);
        let service = live_service(&executor, &clock, &journal);
        assert_eq!(
            service.recheck_pending(),
            Ok(GoogleMutationResult::CompletedTasksDeleted(
                tasks.iter().map(GoogleTask::selection_identity).collect()
            ))
        );
        assert_eq!(executor.operations(), [GoogleOperation::TaskGet; 4]);
        assert!(executor.urls()[0].ends_with("/lists/list-one/tasks/same-task"));
        assert!(executor.urls()[1].ends_with("/lists/list-two/tasks/same-task"));
        assert!(service.pending_status().unwrap().is_none());

        for uncertain in [
            response(json!({"id":"same-task","deleted":false})),
            response(json!({"id":"same-task","deleted":"true"})),
            response(json!({"id":"same-task","hidden":true})),
            response(json!({"id":"wrong-task","deleted":true})),
            response(json!({"deleted":true})),
            response(json!({"kind":"unexpected","id":"same-task","deleted":true})),
            response(json!([{"id":"same-task","deleted":true}])),
            status(500),
        ] {
            journal.acquire(NAMESPACE).unwrap().save(&pending).unwrap();
            let executor = FakeExecutor::new([response(marker.clone()), uncertain]);
            let service = live_service(&executor, &clock, &journal);
            assert!(service.recheck_pending().is_err());
            assert!(service.pending_status().unwrap().is_some());
            assert_eq!(executor.operations(), [GoogleOperation::TaskGet; 2]);
        }
    }

    #[test]
    fn completed_task_delete_uses_composite_ids_and_persists_group_before_four_parallel_writes() {
        let tasks = vec![
            completed_google_task("same", "list-a", None),
            completed_google_task("same", "list-b", None),
            completed_google_task("third", "list-a", None),
            completed_google_task("fourth", "list-c", None),
        ];
        let saved = Arc::new(AtomicBool::new(false));
        let journal = ObservedJournal {
            inner: MemoryMutationJournalStore::default(),
            saved: Arc::clone(&saved),
        };
        let executor = BatchDeleteExecutor::new(
            tasks.iter().map(|task| {
                (
                    task.selection_identity(),
                    completed_task_value(&task.id, &task.task_list_id, task.parent.as_deref()),
                )
            }),
            Some(4),
            None,
            true,
            saved,
        );
        let clock = FakeClock;
        let service = GoogleMutationService::new(&executor, &clock, &journal, NAMESPACE).unwrap();

        let outcome = service
            .delete_completed_tasks(&tasks, MutationAuthorization::ConfirmedDelete)
            .unwrap();

        assert_eq!(outcome.verified.len(), 4);
        assert!(outcome.unresolved.is_empty());
        assert_eq!(outcome.skipped, 0);
        assert_eq!(outcome.failure, None);
        assert_eq!(executor.maximum_active(), 4);
        assert_eq!(executor.operations_deleted().len(), 4);
        assert!(
            executor
                .every_delete_had_durable_journal
                .load(Ordering::SeqCst)
        );
        let actual = outcome.verified.into_iter().collect::<HashSet<_>>();
        assert_eq!(
            actual,
            tasks.iter().map(GoogleTask::selection_identity).collect()
        );
        assert!(service.pending_status().unwrap().is_none());
    }

    #[test]
    fn completed_task_delete_preflight_skips_parent_change_and_serializes_ancestor_pair() {
        let mut changed_parent_value = completed_task_value("task", "list-a", Some("old-parent"));
        changed_parent_value["parent"] = Value::String("new-parent".to_owned());
        let changed_parent = completed_google_task("task", "list-a", Some("old-parent"));
        let saved = Arc::new(AtomicBool::new(false));
        let journal = ObservedJournal {
            inner: MemoryMutationJournalStore::default(),
            saved: Arc::clone(&saved),
        };
        let executor = BatchDeleteExecutor::new(
            [(changed_parent.selection_identity(), changed_parent_value)],
            None,
            None,
            true,
            saved,
        );
        let clock = FakeClock;
        let service = GoogleMutationService::new(&executor, &clock, &journal, NAMESPACE).unwrap();
        let outcome = service
            .delete_completed_tasks(&[changed_parent], MutationAuthorization::ConfirmedDelete)
            .unwrap();
        assert_eq!(outcome.skipped, 1);
        assert!(outcome.verified.is_empty());
        assert!(outcome.failure.is_none());
        assert!(executor.operations_deleted().is_empty());
        assert!(service.pending_status().unwrap().is_none());

        let parent = completed_google_task("parent", "list-a", None);
        let child = completed_google_task("child", "list-a", Some("parent"));
        let saved = Arc::new(AtomicBool::new(false));
        let journal = ObservedJournal {
            inner: MemoryMutationJournalStore::default(),
            saved: Arc::clone(&saved),
        };
        let executor = BatchDeleteExecutor::new(
            [
                (
                    parent.selection_identity(),
                    completed_task_value("parent", "list-a", None),
                ),
                (
                    child.selection_identity(),
                    completed_task_value("child", "list-a", Some("parent")),
                ),
            ],
            None,
            None,
            true,
            saved,
        );
        let service = GoogleMutationService::new(&executor, &clock, &journal, NAMESPACE).unwrap();
        let outcome = service
            .delete_completed_tasks(&[child, parent], MutationAuthorization::ConfirmedDelete)
            .unwrap();
        assert_eq!(outcome.verified.len(), 2);
        assert!(outcome.failure.is_none());
        assert_eq!(executor.maximum_active(), 1);
        assert_eq!(executor.operations_deleted().len(), 2);
    }

    #[test]
    fn completed_task_delete_stops_after_uncertain_group_and_recovers_read_only() {
        let tasks = (1..=5)
            .map(|index| completed_google_task(&format!("task-{index}"), "list-a", None))
            .collect::<Vec<_>>();
        let uncertain = tasks[0].selection_identity();
        let saved = Arc::new(AtomicBool::new(false));
        let journal = ObservedJournal {
            inner: MemoryMutationJournalStore::default(),
            saved: Arc::clone(&saved),
        };
        let executor = BatchDeleteExecutor::new(
            tasks.iter().map(|task| {
                (
                    task.selection_identity(),
                    completed_task_value(&task.id, &task.task_list_id, task.parent.as_deref()),
                )
            }),
            Some(4),
            Some(uncertain.clone()),
            false,
            saved,
        );
        let clock = FakeClock;
        let service = GoogleMutationService::new(&executor, &clock, &journal, NAMESPACE).unwrap();

        let outcome = service
            .delete_completed_tasks(&tasks, MutationAuthorization::ConfirmedDelete)
            .unwrap();
        assert_eq!(outcome.verified.len(), 3);
        assert_eq!(outcome.unresolved, vec![uncertain.clone()]);
        assert_eq!(outcome.failure, Some(GoogleMutationError::OutcomeUnknown));
        assert_eq!(executor.operations_deleted().len(), 4);
        assert_eq!(executor.maximum_active(), 4);
        assert!(
            executor
                .every_delete_had_durable_journal
                .load(Ordering::SeqCst)
        );
        let pending = journal
            .inner
            .acquire(NAMESPACE)
            .unwrap()
            .load(NAMESPACE)
            .unwrap()
            .unwrap();
        assert_eq!(
            pending.resource_id.as_deref(),
            Some(uncertain.task_id.as_str())
        );
        assert!(pending.related_completed_deletes.is_none());
        assert!(matches!(
            pending.verification,
            PendingVerification::DeleteCompletedTask { .. }
        ));
        let attempt_id = pending.attempt_id.clone();
        assert!(
            !executor
                .operations_deleted()
                .contains(&tasks[4].selection_identity())
        );

        assert_eq!(
            service.recheck_pending(),
            Err(GoogleMutationError::VerificationFailed)
        );
        let still_pending = journal
            .inner
            .acquire(NAMESPACE)
            .unwrap()
            .load(NAMESPACE)
            .unwrap()
            .unwrap();
        assert_eq!(still_pending.attempt_id, attempt_id);
        assert_eq!(executor.operations_deleted().len(), 4);

        executor.remove_task(&uncertain);
        assert_eq!(
            service.recheck_pending().unwrap(),
            GoogleMutationResult::CompletedTasksDeleted(vec![uncertain.clone()])
        );
        assert!(service.pending_status().unwrap().is_none());
        assert_eq!(executor.operations_deleted().len(), 4);
        assert!(
            executor
                .tasks
                .lock()
                .unwrap()
                .contains_key(&tasks[4].selection_identity())
        );
    }

    fn timed_draft(summary: &str) -> EventDraft {
        let offset = FixedOffset::west_opt(8 * 60 * 60).unwrap();
        let start = DateTime::parse_from_rfc3339("2026-03-08T09:00:00-08:00").unwrap();
        let end = DateTime::parse_from_rfc3339("2026-03-08T10:00:00-08:00").unwrap();
        assert_eq!(start.offset(), &offset);
        EventDraft {
            summary: summary.to_owned(),
            location: None,
            start: EventTimeDraft::Timed {
                instant: start,
                time_zone: Some("America/Los_Angeles".to_owned()),
            },
            end: EventTimeDraft::Timed {
                instant: end,
                time_zone: Some("America/Los_Angeles".to_owned()),
            },
        }
    }

    #[test]
    fn create_event_uses_explicit_auth_and_exact_read_back() {
        let executor = FakeExecutor::new([
            response(calendar("writer")),
            response(json!({"id":"evt-1"})),
            response(timed_event("evt-1", "Planning")),
        ]);
        let clock = FakeClock;
        let journal = MemoryMutationJournalStore::default();
        let service = live_service(&executor, &clock, &journal);

        let result = service
            .create_event(
                "cal-1",
                timed_draft("Planning"),
                MutationAuthorization::UserSave,
            )
            .unwrap();

        assert!(matches!(result, GoogleMutationResult::EventVerified(_)));
        assert_eq!(
            executor.operations(),
            [
                GoogleOperation::CalendarGet,
                GoogleOperation::EventInsert,
                GoogleOperation::EventGet
            ]
        );
        let bodies = executor.bodies();
        let body = bodies[1].as_ref().unwrap();
        assert_eq!(body["summary"], "Planning");
        assert_eq!(body["start"]["dateTime"], "2026-03-08T09:00:00-08:00");
        assert!(executor.urls()[1].contains("sendUpdates=none"));
        assert_eq!(
            executor.operations().get(1).copied(),
            Some(GoogleOperation::EventInsert)
        );
        assert!(
            journal
                .acquire(NAMESPACE)
                .unwrap()
                .load(NAMESPACE)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn unresolved_patch_blocks_new_writes_and_recovery_only_reads() {
        let executor = FakeExecutor::new([
            response(calendar("writer")),
            response(timed_event("evt-1", "Before")),
            Planned::Error(GoogleRunnerError::MutationOutcomeUnknown(
                UnknownOutcomeReason::DeadlineExceeded,
            )),
            response(timed_event("evt-1", "After")),
        ]);
        let clock = FakeClock;
        let journal = MemoryMutationJournalStore::default();
        let service = live_service(&executor, &clock, &journal);
        let identity = CalendarEventIdentity {
            calendar_id: "cal-1".to_owned(),
            event_id: "evt-1".to_owned(),
        };

        assert_eq!(
            service.patch_event(
                &identity,
                EventPatch {
                    summary: Some("After".to_owned()),
                    ..EventPatch::default()
                },
                MutationAuthorization::UserSave,
            ),
            Err(GoogleMutationError::OutcomeUnknown)
        );
        assert_eq!(
            service.pending_status().unwrap(),
            Some(PendingMutationStatus {
                operation: GoogleOperation::EventPatch,
                identity_known: true,
            })
        );
        assert!(matches!(
            service.create_task_list(
                TaskListDraft {
                    title: "Blocked".to_owned()
                },
                MutationAuthorization::UserSave
            ),
            Err(GoogleMutationError::PendingVerification)
        ));
        assert!(matches!(
            service.recheck_pending().unwrap(),
            GoogleMutationResult::EventVerified(_)
        ));
        assert_eq!(
            executor.operations(),
            [
                GoogleOperation::CalendarGet,
                GoogleOperation::EventGet,
                GoogleOperation::EventPatch,
                GoogleOperation::EventGet,
            ]
        );
        assert!(service.pending_status().unwrap().is_none());
    }

    #[test]
    fn event_location_mismatch_fails_exact_read_back_and_keeps_journal() {
        let mut current = timed_event("evt-1", "Planning");
        current["location"] = Value::String("Room A".to_owned());
        let executor = FakeExecutor::new([
            response(calendar("writer")),
            response(current.clone()),
            response(json!({})),
            response(current),
        ]);
        let clock = FakeClock;
        let journal = MemoryMutationJournalStore::default();
        let service = live_service(&executor, &clock, &journal);
        let identity = CalendarEventIdentity {
            calendar_id: "cal-1".to_owned(),
            event_id: "evt-1".to_owned(),
        };

        assert_eq!(
            service.patch_event(
                &identity,
                EventPatch {
                    location: Some("Room B".to_owned()),
                    ..EventPatch::default()
                },
                MutationAuthorization::UserSave,
            ),
            Err(GoogleMutationError::VerificationFailed)
        );
        assert!(service.pending_status().unwrap().is_some());
    }

    #[test]
    fn calendar_event_delete_accepts_exact_cancelled_tombstone() {
        let identity = CalendarEventIdentity {
            calendar_id: "cal-1".to_owned(),
            event_id: "evt-1".to_owned(),
        };
        let executor = FakeExecutor::new([
            response(calendar("owner")),
            response(timed_event("evt-1", "Meeting")),
            response(json!({})),
            response(json!({"kind":"calendar#event","id":"evt-1","status":"cancelled"})),
        ]);
        let clock = FakeClock;
        let journal = MemoryMutationJournalStore::default();
        let service = live_service(&executor, &clock, &journal);
        assert_eq!(
            service.delete_event(&identity, MutationAuthorization::ConfirmedDelete),
            Ok(GoogleMutationResult::ResourceDeleted)
        );
        assert!(service.pending_status().unwrap().is_none());
        assert_eq!(
            executor.operations(),
            [
                GoogleOperation::CalendarGet,
                GoogleOperation::EventGet,
                GoogleOperation::EventDelete,
                GoogleOperation::EventGet
            ]
        );
        assert!(executor.urls()[3].ends_with("/calendars/cal-1/events/evt-1"));
    }

    #[test]
    fn calendar_event_delete_recovery_checks_exact_tombstone_without_repeating_delete() {
        let clock = FakeClock;
        let identity = CalendarEventIdentity {
            calendar_id: "cal-1".to_owned(),
            event_id: "evt-1".to_owned(),
        };
        let journal = MemoryMutationJournalStore::default();
        let executor = FakeExecutor::new([
            response(calendar("owner")),
            response(timed_event("evt-1", "Meeting")),
            response(json!({})),
            response(json!({"id":"evt-1","status":"confirmed"})),
        ]);
        let service = live_service(&executor, &clock, &journal);
        assert_eq!(
            service.delete_event(&identity, MutationAuthorization::ConfirmedDelete),
            Err(GoogleMutationError::VerificationFailed)
        );
        for uncertain in [
            response(json!({"id":"wrong-event","status":"cancelled"})),
            response(json!({"status":"cancelled"})),
            response(json!({"id":"evt-1","status":"tentative"})),
            response(json!({"id":"evt-1","status":true})),
            response(json!({"id":"evt-1","status":"cancelled","kind":"tasks#task"})),
            response(json!({"id":"evt-1","status":"cancelled","recurringEventId":"parent"})),
            response(
                json!({"id":"evt-1","status":"cancelled","originalStartTime":{"date":"2026-01-01"}}),
            ),
            response(json!([{"id":"evt-1","status":"cancelled"}])),
            status(403),
            status(410),
            status(500),
        ] {
            let executor = FakeExecutor::new([uncertain]);
            let service = live_service(&executor, &clock, &journal);
            assert!(service.recheck_pending().is_err());
            assert!(service.pending_status().unwrap().is_some());
            assert_eq!(executor.operations(), [GoogleOperation::EventGet]);
        }
        let executor = FakeExecutor::new([response(json!({"id":"evt-1","status":"cancelled"}))]);
        let service = live_service(&executor, &clock, &journal);
        assert_eq!(
            service.recheck_pending(),
            Ok(GoogleMutationResult::ResourceDeleted)
        );
        assert_eq!(executor.operations(), [GoogleOperation::EventGet]);
        assert!(executor.urls()[0].ends_with("/calendars/cal-1/events/evt-1"));
        assert!(service.pending_status().unwrap().is_none());
    }

    #[test]
    fn delete_with_nonzero_exit_uses_one_exact_absence_read() {
        let executor = FakeExecutor::new([
            response(calendar("owner")),
            response(timed_event("evt-1", "Planning")),
            status(500),
            status(404),
        ]);
        let clock = FakeClock;
        let journal = MemoryMutationJournalStore::default();
        let service = live_service(&executor, &clock, &journal);
        let identity = CalendarEventIdentity {
            calendar_id: "cal-1".to_owned(),
            event_id: "evt-1".to_owned(),
        };

        assert_eq!(
            service.delete_event(&identity, MutationAuthorization::ConfirmedDelete),
            Ok(GoogleMutationResult::ResourceDeleted)
        );
        assert_eq!(
            executor.operations(),
            [
                GoogleOperation::CalendarGet,
                GoogleOperation::EventGet,
                GoogleOperation::EventDelete,
                GoogleOperation::EventGet,
            ]
        );
    }

    #[test]
    fn task_move_verifies_destination_carry_fields_and_source_absence() {
        let source = task("task-1", "list-a", "Carry", None);
        let executor = FakeExecutor::new([
            response(source.clone()),
            response(json!({"id":"task-2"})),
            response(task("task-2", "list-b", "Carry", None)),
            status(404),
        ]);
        let clock = FakeClock;
        let journal = MemoryMutationJournalStore::default();
        let service = live_service(&executor, &clock, &journal);
        let expected = GoogleTask::decode_api(&source, "list-a").unwrap();

        assert!(matches!(
            service
                .move_task(&expected, "list-b", MutationAuthorization::UserSave)
                .unwrap(),
            GoogleMutationResult::TaskVerified(_)
        ));
        assert_eq!(
            executor.operations(),
            [
                GoogleOperation::TaskGet,
                GoogleOperation::TaskMove,
                GoogleOperation::TaskGet,
                GoogleOperation::TaskGet
            ]
        );
        assert!(executor.bodies()[1].is_none());
    }

    struct SyntheticTaskMoveHook {
        fail: bool,
        observed: Mutex<Vec<(TaskSelectionIdentity, String)>>,
    }

    impl VerifiedTaskMoveHook for SyntheticTaskMoveHook {
        fn prepare_verified_move(
            &self,
            source: &TaskSelectionIdentity,
            destination: &GoogleTask,
        ) -> Result<(), VerifiedTaskMoveHookError> {
            self.observed
                .lock()
                .unwrap()
                .push((source.clone(), destination.id.clone()));
            if self.fail {
                Err(VerifiedTaskMoveHookError)
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn verified_move_hook_success_runs_for_normal_move_before_journal_clear() {
        let executor = FakeExecutor::new([
            response(task("task-1", "list-a", "Carry", None)),
            response(json!({"id":"task-2"})),
            response(task("task-2", "list-b", "Carry", None)),
            status(404),
        ]);
        let clock = FakeClock;
        let journal = MemoryMutationJournalStore::default();
        let hook = SyntheticTaskMoveHook {
            fail: false,
            observed: Mutex::new(Vec::new()),
        };
        let service = live_service(&executor, &clock, &journal).with_verified_task_move_hook(&hook);
        let source =
            GoogleTask::decode_api(&task("task-1", "list-a", "Carry", None), "list-a").unwrap();

        assert!(matches!(
            service
                .move_task(&source, "list-b", MutationAuthorization::UserSave)
                .unwrap(),
            GoogleMutationResult::TaskVerified(_)
        ));
        assert_eq!(
            hook.observed.lock().unwrap().as_slice(),
            [(
                TaskSelectionIdentity {
                    task_list_id: "list-a".to_owned(),
                    task_id: "task-1".to_owned(),
                },
                "task-2".to_owned(),
            )]
        );
        assert!(
            journal
                .acquire(NAMESPACE)
                .unwrap()
                .load(NAMESPACE)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn failed_verified_move_hook_keeps_journal_for_read_only_recovery_retry() {
        let executor = FakeExecutor::new([
            response(task("task-1", "list-a", "Carry", None)),
            response(json!({"id":"task-2"})),
            response(task("task-2", "list-b", "Carry", None)),
            status(404),
        ]);
        let clock = FakeClock;
        let journal = MemoryMutationJournalStore::default();
        let failing_hook = SyntheticTaskMoveHook {
            fail: true,
            observed: Mutex::new(Vec::new()),
        };
        let service =
            live_service(&executor, &clock, &journal).with_verified_task_move_hook(&failing_hook);
        let source =
            GoogleTask::decode_api(&task("task-1", "list-a", "Carry", None), "list-a").unwrap();
        assert_eq!(
            service.move_task(&source, "list-b", MutationAuthorization::UserSave),
            Err(GoogleMutationError::TaskMoveMetadataUnavailable)
        );
        assert_eq!(
            service.pending_status().unwrap().unwrap().operation,
            GoogleOperation::TaskMove
        );

        let failed_recovery_executor = FakeExecutor::new([
            response(task("task-2", "list-b", "Carry", None)),
            status(404),
        ]);
        let failed_recovery_hook = SyntheticTaskMoveHook {
            fail: true,
            observed: Mutex::new(Vec::new()),
        };
        let failed_recovery_service = live_service(&failed_recovery_executor, &clock, &journal)
            .with_verified_task_move_hook(&failed_recovery_hook);
        assert_eq!(
            failed_recovery_service.recheck_pending(),
            Err(GoogleMutationError::TaskMoveMetadataUnavailable)
        );
        assert_eq!(
            failed_recovery_service
                .pending_status()
                .unwrap()
                .unwrap()
                .operation,
            GoogleOperation::TaskMove
        );

        let recovery_executor = FakeExecutor::new([
            response(task("task-2", "list-b", "Carry", None)),
            status(404),
        ]);
        let recovery_hook = SyntheticTaskMoveHook {
            fail: false,
            observed: Mutex::new(Vec::new()),
        };
        let recovery_service = live_service(&recovery_executor, &clock, &journal)
            .with_verified_task_move_hook(&recovery_hook);
        assert!(matches!(
            recovery_service.recheck_pending().unwrap(),
            GoogleMutationResult::TaskVerified(task) if task.id == "task-2"
        ));
        assert_eq!(
            recovery_hook.observed.lock().unwrap().as_slice(),
            [(
                TaskSelectionIdentity {
                    task_list_id: "list-a".to_owned(),
                    task_id: "task-1".to_owned(),
                },
                "task-2".to_owned(),
            )]
        );
        assert!(recovery_service.pending_status().unwrap().is_none());
    }

    #[test]
    fn reorder_requires_complete_unique_positions_and_expected_adjacency() {
        let target_json = task("task-1", "list-a", "Carry", Some("00000000000000000000"));
        let previous_json = task("task-2", "list-a", "Previous", Some("00000000000000000001"));
        let executor = FakeExecutor::new([
            response(target_json.clone()),
            response(json!({})),
            response(json!({"items":[target_json.clone(), previous_json]})),
        ]);
        let clock = FakeClock;
        let journal = MemoryMutationJournalStore::default();
        let service = live_service(&executor, &clock, &journal);
        let target = GoogleTask::decode_api(&target_json, "list-a").unwrap();

        assert!(matches!(
            service
                .reorder_task(&target, None, MutationAuthorization::UserSave)
                .unwrap(),
            GoogleMutationResult::TaskVerified(_)
        ));
        assert_eq!(
            executor.operations(),
            [
                GoogleOperation::TaskGet,
                GoogleOperation::TaskReorder,
                GoogleOperation::TasksList
            ]
        );
    }

    #[test]
    fn unsubmitted_write_clears_the_journal_without_retry() {
        let executor = FakeExecutor::new([Planned::Error(GoogleRunnerError::MutationUnsubmitted(
            UnsubmittedReason::Cancelled,
        ))]);
        let clock = FakeClock;
        let journal = MemoryMutationJournalStore::default();
        let service = live_service(&executor, &clock, &journal);

        assert_eq!(
            service.create_task_list(
                TaskListDraft {
                    title: "Inbox".to_owned()
                },
                MutationAuthorization::UserSave
            ),
            Err(GoogleMutationError::Unsubmitted)
        );
        assert_eq!(executor.operations(), [GoogleOperation::TaskListInsert]);
        assert!(service.pending_status().unwrap().is_none());
    }

    #[test]
    fn mutation_diagnostic_result_mapping_keeps_uncertain_writes_pending() {
        assert_eq!(
            MutationDiagnosticOutcome::from_result(&Ok(GoogleMutationResult::ResourceDeleted)),
            MutationDiagnosticOutcome::Verified
        );
        assert_eq!(
            MutationDiagnosticOutcome::from_result(&Err(GoogleMutationError::OutcomeUnknown)),
            MutationDiagnosticOutcome::PendingVerification
        );
        assert_eq!(
            MutationDiagnosticOutcome::from_result(&Err(GoogleMutationError::Unsubmitted)),
            MutationDiagnosticOutcome::Rejected
        );
        assert_eq!(
            MutationDiagnosticOutcome::from_result(&Err(GoogleMutationError::VerificationFailed)),
            MutationDiagnosticOutcome::Failure
        );

        let unresolved = super::CompletedTaskDeletionOutcome {
            verified: vec![],
            skipped: 0,
            unresolved: vec![TaskSelectionIdentity {
                task_list_id: "PRIVATE LIST ID".to_owned(),
                task_id: "PRIVATE TASK ID".to_owned(),
            }],
            failure: Some(GoogleMutationError::OutcomeUnknown),
        };
        assert_eq!(
            MutationDiagnosticOutcome::from_completed_task_deletion(&unresolved),
            MutationDiagnosticOutcome::PendingVerification
        );
        assert!(
            !format!(
                "{:?}",
                MutationDiagnosticOutcome::from_completed_task_deletion(&unresolved)
            )
            .contains("PRIVATE")
        );
    }

    #[test]
    fn task_patch_clear_due_is_explicit_null_and_completion_is_separate_auth() {
        let current = task("task-1", "list-a", "Carry", None);
        let updated =
            json!({"id":"task-1","title":"Carry","notes":"synthetic notes","status":"needsAction"});
        let executor = FakeExecutor::new([
            response(current.clone()),
            Planned::Error(GoogleRunnerError::MutationOutcomeUnknown(
                UnknownOutcomeReason::DeadlineExceeded,
            )),
            response(updated),
        ]);
        let clock = FakeClock;
        let journal = MemoryMutationJournalStore::default();
        let service = live_service(&executor, &clock, &journal);
        let identity = TaskSelectionIdentity {
            task_list_id: "list-a".to_owned(),
            task_id: "task-1".to_owned(),
        };

        assert!(matches!(
            service.patch_task(
                &identity,
                TaskPatch {
                    due: MutationDraftValue::Clear,
                    ..TaskPatch::default()
                },
                MutationAuthorization::UserSave,
            ),
            Err(GoogleMutationError::OutcomeUnknown)
        ));
        assert!(matches!(
            service.recheck_pending().unwrap(),
            GoogleMutationResult::TaskVerified(_)
        ));
        assert_eq!(executor.bodies()[1], Some(json!({"due":null})));

        let no_auth_executor = FakeExecutor::new([]);
        let no_auth_service = live_service(&no_auth_executor, &clock, &journal);
        assert!(matches!(
            no_auth_service.set_task_completed(&identity, true, MutationAuthorization::UserSave),
            Err(GoogleMutationError::AuthorizationRequired)
        ));
    }

    #[test]
    fn demo_service_only_forwards_synthetic_intents() {
        let service = DemoMutationService::new();
        service
            .apply(DemoMutationIntent::CreateTaskList {
                title: "Synthetic only".to_owned(),
            })
            .unwrap();
        let list_id = service.snapshot().unwrap().task_list_ids.remove(0);
        service
            .apply(DemoMutationIntent::CreateTask {
                task_list_id: list_id,
                title: "Local task".to_owned(),
            })
            .unwrap();
        let task_id = service.snapshot().unwrap().tasks[0].id.clone();
        service
            .apply(DemoMutationIntent::SetTaskCompleted {
                task_id: task_id.clone(),
                completed: true,
            })
            .unwrap();
        let completed = service.snapshot().unwrap().tasks.remove(0);
        assert!(completed.completed);
        service
            .apply(DemoMutationIntent::DeleteCompletedTasks {
                identities: vec![TaskSelectionIdentity {
                    task_list_id: completed.task_list_id,
                    task_id: completed.id,
                }],
            })
            .unwrap();
        assert!(service.snapshot().unwrap().tasks.is_empty());
    }

    #[test]
    fn journal_debug_redacts_private_draft_and_account_identity() {
        let record = PendingMutation::new(
            NAMESPACE,
            MutationOperation::TaskInsert,
            None,
            PendingVerification::Task {
                task_list_id: "private-list".to_owned(),
                expected: super::TaskBodyExpected {
                    title: Some("private title".to_owned()),
                    notes: Some("private notes".to_owned()),
                    due: super::DueExpectation::Ignore,
                    completed: Some(false),
                },
            },
            SystemTime::now(),
        );
        let debug = format!("{record:?}");
        assert!(!debug.contains("private title"));
        assert!(!debug.contains("private notes"));
        assert!(!debug.contains("private-list"));
        assert!(!debug.contains(NAMESPACE));
    }

    #[test]
    fn pending_mutation_keeps_legacy_single_record_json_compatible() {
        let record = PendingMutation::new(
            NAMESPACE,
            MutationOperation::TaskDelete,
            Some("task-1".to_owned()),
            PendingVerification::DeleteTask {
                task_list_id: "list-1".to_owned(),
            },
            SystemTime::now(),
        );
        let encoded = serde_json::to_vec(&record).unwrap();
        assert!(!String::from_utf8_lossy(&encoded).contains("related_completed_deletes"));
        let decoded: PendingMutation = serde_json::from_slice(&encoded).unwrap();
        assert!(decoded.related_completed_deletes.is_none());
        assert_eq!(decoded.attempt_id, record.attempt_id);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn file_journal_round_trips_minimum_record_atomically_and_clears_by_attempt() {
        let dir = std::env::temp_dir().join(format!(
            "g-calendar-mutation-journal-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pending.json");
        let store = FileMutationJournalStore::at_path(NAMESPACE, &path);
        let record = PendingMutation::new(
            NAMESPACE,
            MutationOperation::TaskListPatch,
            Some("list-1".to_owned()),
            PendingVerification::TaskList {
                expected_title: Some("Updated".to_owned()),
            },
            SystemTime::now(),
        );
        {
            let mut lease = store.acquire(NAMESPACE).unwrap();
            lease.save(&record).unwrap();
            assert_eq!(
                lease.load(NAMESPACE).unwrap().unwrap().attempt_id,
                record.attempt_id
            );
            assert!(lease.clear(NAMESPACE, "wrong-attempt").is_err());
            lease.clear(NAMESPACE, &record.attempt_id).unwrap();
            assert!(lease.load(NAMESPACE).unwrap().is_none());
        }
        assert!(!path.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn account_namespace_and_attempt_ids_are_strict() {
        assert!(is_account_namespace(NAMESPACE));
        assert!(!is_account_namespace("../"));
        let record = PendingMutation::new(
            NAMESPACE,
            MutationOperation::TaskListInsert,
            None,
            PendingVerification::TaskList {
                expected_title: Some("Synthetic".to_owned()),
            },
            UNIX_EPOCH,
        );
        assert!(valid_attempt_id(&record.attempt_id));
        assert!(
            GoogleMutationService::new(
                &FakeExecutor::new([]),
                &FakeClock,
                &MemoryMutationJournalStore::default(),
                "setup"
            )
            .is_err()
        );
    }
}
