//! macOS application shell that connects the Rust workspace UI to Google REST.

use crate::automatic_notifications::{
    AUTOMATIC_NOTIFICATION_MAXIMUM_OFFSET_MINUTES, AutomaticNotificationRead,
    AutomaticNotificationReconciliation, from_notification_request, plan_read, reconcile_pending,
    to_notification_request,
};
use crate::calendar_cache::CalendarRangeCache;
use crate::calendar_ranges::{CalendarDatePolicy, CalendarDateRange, CalendarPresentationMode};
use crate::diagnostics::{DiagnosticEvent, DiagnosticsLogger};
use crate::domain::{
    CalendarEvent, CalendarEventIdentity, DateOnly, EventTime, GoogleTask, TaskList,
    TaskSelectionIdentity,
};
use crate::google_account_avatar::{AVATAR_SIDE, AccountAvatar, AvatarLoadTag};
use crate::google_credentials::{
    GoogleAuthorizationPersistence, GoogleCredentialStoreError, GoogleKeychainSecretStore,
    GoogleOAuthCredential, ReadOnlyPreviewKeychain, SecretStoring, account_namespace,
    load_configuration, load_credential, saved_rust_or_legacy_profile, store_configuration,
};
use crate::google_desktop_login::{
    GoogleDesktopLogin, GoogleDesktopLoginError, SystemOAuthBrowser,
    SystemOAuthLoopbackListenerFactory,
};
use crate::google_diagnostics_adapter::{
    DiagnosticGoogleHttpClient, DiagnosticGoogleMutationObserver,
};
use crate::google_gws::GwsExecutableResolver;
use crate::google_http_macos::GoogleURLSessionHTTPClient;
use crate::google_mutations::{
    CalendarDraft, CompletedTaskDeletionOutcome, EventDraft, EventPatch, EventTimeDraft,
    FileMutationJournalStore, GoogleMutationError, GoogleMutationResult, GoogleMutationService,
    MutationDiagnosticOutcome, MutationDiagnosticsObserver, MutationDraftValue, TaskDraft,
    TaskListDraft, TaskPatch, VerifiedTaskMoveHook, VerifiedTaskMoveHookError,
};
use crate::google_oauth::GoogleOAuthClientConfiguration;
use crate::google_request::{GoogleOperation, GoogleRequest, MutationAuthorization};
use crate::google_runner::{
    CancellationError, GoogleHttpClient, GoogleRunnerError, HttpFailure, ReadCancellation,
    SystemRunnerClock,
};
use crate::google_service::{GoogleReadError, GoogleReadService, GoogleRequestExecutor};
use crate::google_transport::{
    GoogleTransportKind, GoogleTransportPreferences, GwsExecutablePreference,
};
use crate::google_transport_runtime::{GoogleTransportRuntime, ReadOnlyGoogleExecutor};
use crate::local_event_reminders::{
    FileLocalEventReminderStore, LocalEventReminderRecord, LocalEventReminderStoring,
};
use crate::local_task_metadata::{
    FileLocalTaskMetadataStore, LocalTaskMetadata, LocalTaskMetadataError,
    LocalTaskMetadataIdentity, LocalTaskMetadataMigration, LocalTaskMetadataStoring,
};
use crate::macos_login_item::{
    DisabledLoginItemService, LoginItemError, LoginItemServicing, MacOSLoginItemService,
};
use crate::macos_notifications::{
    AUTOMATIC_NOTIFICATION_PREFIX, EventReminderAction, EventReminderObservation,
    EventReminderRead, MacOSNotificationCenter, NotificationAuthorization, NotificationCenter,
    NotificationError, NotificationRequest, NotificationStatus, PendingNotificationSummary,
    REST_NOTIFICATION_PREFIX, TASK_NOTIFICATION_PREFIX, plan_event_reminder_reconciliation,
    save_event_reminder_metadata, scoped_event_reminder_identifier,
};
use crate::macos_preferences::{
    DiagnosticsPreferencesStorage, GoogleTransportPreferencesStorage,
    LegacyDiagnosticsPreferencesStorage, LegacyGoogleTransportPreferencesStorage,
    LegacyStartupPreferencesStorage, LegacyWorkspaceShortcutPreferencesStorage,
    StartupPreferencesStorage, WorkspaceShortcutPreferencesStorage, legacy_task_preferences,
};
use crate::macos_timezone::local_time_zone;
use crate::notification_preferences::{
    FileNotificationPreferencesStore, NotificationPreferences,
    legacy_automatic_notifications_enabled,
};
use crate::product_ui::{
    CalendarResizeEdge, ProductIntent, ProductTransport, ProductUiEnvironment, ProductUiState,
    SupportProvider, TaskFormData, TaskListFormData, WorkspaceUiStatus,
};
use crate::shortcut_preferences::{
    WorkspaceShortcutAction, WorkspaceShortcutBinding, WorkspaceShortcutSettings,
};
use crate::snapshot_reducer::{self, VerifiedMutation};
use crate::snapshot_store::{FileSnapshotStore, MemorySnapshotStore, SnapshotStoring};
use crate::task_ordering::{TaskOrdering, TaskSortMode};
use crate::task_preferences::TaskWorkspacePreferences;
use crate::task_preferences_store::FileTaskPreferencesStore;
use crate::ui_dialog;
use crate::ui_preferences::{
    AppPreferences, AppPreferencesStorage, AppearancePreference, CalendarWeekStart,
    MacOSUserDefaultsPreferences, system_first_weekday,
};
use crate::workspace_snapshot::WorkspaceSnapshot;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, Utc};
use chrono_tz::Tz;
use eframe::egui;
use ring::digest::{SHA256, digest};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

const MAX_PARALLEL_READS: usize = 4;
const LOGIN_CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);
const AUTOMATIC_NOTIFICATION_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);

enum BackgroundMessage {
    SignIn {
        generation: u64,
        configuration: GoogleOAuthClientConfiguration,
        result: Result<GoogleOAuthCredential, GoogleDesktopLoginError>,
    },
    Refresh {
        generation: u64,
        result: Result<WorkspaceSnapshot, GoogleReadError>,
        persistence_failed: bool,
    },
    AccountAvatarReady {
        tag: AvatarLoadTag,
        avatar: AccountAvatar,
    },
    AccountPreviewRead {
        generation: u64,
        result: Result<WorkspaceSnapshot, GoogleReadError>,
    },
    AutomaticAuthorization {
        generation: u64,
        namespace: String,
        result: Result<NotificationStatus, NotificationError>,
    },
    SettingsNotificationStatus {
        result: Result<NotificationStatus, NotificationError>,
    },
    ExternalActionFinished {
        action: ExternalAction,
        success: bool,
    },
    DiagnosticsCleared {
        result: Result<(), ()>,
    },
    AutomaticPermission {
        generation: u64,
        namespace: String,
        result: Result<bool, NotificationError>,
    },
    AutomaticRead {
        generation: u64,
        namespace: String,
        result: Result<AutomaticNotificationRead, GoogleReadError>,
    },
    AutomaticPending {
        generation: u64,
        namespace: String,
        read: AutomaticNotificationRead,
        result: Result<Vec<NotificationRequest>, NotificationError>,
    },
    AutomaticUpserts {
        generation: u64,
        namespace: String,
        reconciliation: AutomaticNotificationReconciliation,
        result: Result<(), NotificationError>,
    },
    AutomaticPruned {
        generation: u64,
        namespace: String,
        result: Result<(), NotificationError>,
    },
    AutomaticCleanupCandidates {
        generation: u64,
        namespace: String,
        result: Result<Vec<PendingNotificationSummary>, NotificationError>,
    },
    AutomaticCleanupComplete {
        generation: u64,
        namespace: String,
        result: Result<(), NotificationError>,
    },
    EventReminderStatus {
        generation: u64,
        namespace: String,
        identity: CalendarEventIdentity,
        request: NotificationRequest,
        permission_request_attempted: bool,
        result: Result<NotificationStatus, NotificationError>,
    },
    EventReminderPermission {
        generation: u64,
        namespace: String,
        identity: CalendarEventIdentity,
        request: NotificationRequest,
        result: Result<bool, NotificationError>,
    },
    EventReminderReconcileStatus {
        generation: u64,
        namespace: String,
        result: Result<NotificationStatus, NotificationError>,
    },
    EventReminderReconcileRead {
        generation: u64,
        namespace: String,
        authorization: NotificationAuthorization,
        read: EventReminderRead,
    },
    EventReminderExactRead {
        generation: u64,
        namespace: String,
        expectation: EventSaveExpectation,
        local_reminder_at: Option<DateTime<Utc>>,
        result: Result<Box<CalendarEvent>, GoogleReadError>,
    },
    EventReminderOperation {
        generation: u64,
        namespace: String,
        operation: EventReminderOperation,
        result: Result<(), NotificationError>,
    },
    TaskReminderExactRead {
        generation: u64,
        namespace: String,
        expectation: TaskSaveExpectation,
        local_reminder_at: Option<DateTime<Utc>>,
        result: Result<Box<GoogleTask>, GoogleReadError>,
    },
    TaskReminderStatus {
        generation: u64,
        namespace: String,
        task: Box<GoogleTask>,
        request: NotificationRequest,
        permission_request_attempted: bool,
        allow_permission_request: bool,
        result: Result<NotificationStatus, NotificationError>,
    },
    TaskReminderPermission {
        generation: u64,
        namespace: String,
        task: Box<GoogleTask>,
        request: NotificationRequest,
    },
    TaskReminderOperation {
        generation: u64,
        namespace: String,
        task_id: String,
        operation: TaskReminderOperationKind,
        result: Result<(), NotificationError>,
    },
    TaskReminderReconcileStatus {
        generation: u64,
        namespace: String,
        tasks: Vec<GoogleTask>,
        result: Result<NotificationStatus, NotificationError>,
    },
    TaskReminderReconcileRead {
        generation: u64,
        namespace: String,
        authorization: NotificationAuthorization,
        observations: HashMap<TaskSelectionIdentity, TaskReminderObservation>,
    },
    MutationRecovery {
        generation: u64,
        operation: Option<GoogleOperation>,
        result: Result<Option<GoogleMutationResult>, GoogleMutationError>,
        recovered_move: Option<Box<VerifiedTaskMove>>,
    },
    CompletedTaskDeletion {
        generation: u64,
        requested: Vec<TaskSelectionIdentity>,
        initial_skipped: usize,
        result: Result<CompletedTaskDeletionOutcome, GoogleMutationError>,
    },
    Mutation(Box<MutationMessage>),
}

#[derive(Clone, Copy)]
enum ExternalAction {
    OpenSupport(SupportProvider),
    CopySupportLink(SupportProvider),
}

fn run_external_action(action: ExternalAction) -> bool {
    match action {
        ExternalAction::OpenSupport(provider) => Command::new("/usr/bin/open")
            .arg(provider.url())
            .status()
            .is_ok_and(|status| status.success()),
        ExternalAction::CopySupportLink(provider) => {
            let Ok(mut process) = Command::new("/usr/bin/pbcopy")
                .stdin(Stdio::piped())
                .spawn()
            else {
                return false;
            };
            let Some(mut input) = process.stdin.take() else {
                let _ = process.wait();
                return false;
            };
            let write_succeeded = input.write_all(provider.url().as_bytes()).is_ok();
            drop(input);
            let exited_successfully = process.wait().is_ok_and(|status| status.success());
            write_succeeded && exited_successfully
        }
    }
}

fn demo_mode_blocks_intent(intent: &ProductIntent) -> bool {
    matches!(
        intent,
        ProductIntent::SignIn
            | ProductIntent::CancelSignIn
            | ProductIntent::Refresh
            | ProductIntent::EditTask(_)
            | ProductIntent::RequestTaskDeletion(_)
            | ProductIntent::SetTaskCompleted { .. }
            | ProductIntent::SetTaskFavorite { .. }
            | ProductIntent::ReorderTaskBefore { .. }
            | ProductIntent::ReorderTaskAfter { .. }
            | ProductIntent::MoveTaskToBoard { .. }
            | ProductIntent::SaveTask { .. }
            | ProductIntent::SaveTaskList { .. }
            | ProductIntent::DeleteTaskList { .. }
            | ProductIntent::DeleteTask { .. }
            | ProductIntent::DeleteCompletedTasks { .. }
            | ProductIntent::SaveEvent { .. }
            | ProductIntent::MoveCalendarEvent { .. }
            | ProductIntent::ResizeCalendarEvent { .. }
            | ProductIntent::DeleteEvent { .. }
            | ProductIntent::SaveCalendar(_)
            | ProductIntent::RetryCalendarVerification
            | ProductIntent::SetAutomaticNotificationsEnabled(_)
            | ProductIntent::SetDiagnosticsEnabled(_)
            | ProductIntent::OpenDiagnosticsFolder
            | ProductIntent::ClearDiagnostics
            | ProductIntent::SetGoogleTransport(_)
            | ProductIntent::SetGwsExecutablePath(_)
            | ProductIntent::CheckGwsExecutable
            | ProductIntent::SetAutomaticUpdatesEnabled(_)
            | ProductIntent::CheckForUpdates
            | ProductIntent::SetLoginAtStartup(_)
            | ProductIntent::OpenLoginItemSettings
            | ProductIntent::OpenSupportPage(_)
            | ProductIntent::CopySupportLink(_)
    )
}

struct MutationMessage {
    generation: u64,
    action: MutationAction,
    expectation: MutationExpectation,
    result: Result<GoogleMutationResult, GoogleMutationError>,
}

struct AutomaticUpsertBatch {
    remaining: usize,
    failure: Option<NotificationError>,
    reconciliation: Option<AutomaticNotificationReconciliation>,
}

#[derive(Clone, Copy, Debug)]
enum MutationAction {
    CalendarCreation,
    TaskCompletion,
    TaskReorder,
    TaskMove,
    TaskCreation,
    TaskEdit,
    TaskDeletion,
    EventCreation,
    EventEdit,
    EventMove,
    EventDeletion,
    TaskListCreation,
    TaskListEdit,
    TaskListDeletion,
}

impl MutationAction {
    const fn google_operation(self) -> GoogleOperation {
        match self {
            Self::CalendarCreation => GoogleOperation::CalendarInsert,
            Self::TaskCompletion | Self::TaskEdit => GoogleOperation::TaskPatch,
            Self::TaskReorder => GoogleOperation::TaskReorder,
            Self::TaskMove => GoogleOperation::TaskMove,
            Self::TaskCreation => GoogleOperation::TaskInsert,
            Self::TaskDeletion => GoogleOperation::TaskDelete,
            Self::EventCreation => GoogleOperation::EventInsert,
            Self::EventEdit | Self::EventMove => GoogleOperation::EventPatch,
            Self::EventDeletion => GoogleOperation::EventDelete,
            Self::TaskListCreation => GoogleOperation::TaskListInsert,
            Self::TaskListEdit => GoogleOperation::TaskListPatch,
            Self::TaskListDeletion => GoogleOperation::TaskListDelete,
        }
    }
}

enum MutationExpectation {
    CalendarSave(CalendarDraft),
    TaskCompletion(TaskCompletionExpectation),
    TaskReorder(TaskReorderExpectation),
    TaskMove(TaskMoveExpectation),
    TaskSave(TaskSaveExpectation),
    TaskDelete(TaskSelectionIdentity),
    EventSave(EventSaveExpectation),
    EventMove(EventMoveExpectation),
    EventDelete(CalendarEventIdentity),
    TaskListSave(TaskListSaveExpectation),
    TaskListDelete(String),
}

struct TaskSaveExpectation {
    identity: Option<TaskSelectionIdentity>,
    task_list_id: String,
    title: String,
    notes: String,
    due: Option<DateOnly>,
    local_reminder_at: Option<DateTime<Utc>>,
}

#[derive(Clone)]
struct TaskCompletionExpectation {
    identity: TaskSelectionIdentity,
    completed: bool,
}

struct TaskReorderExpectation {
    identity: TaskSelectionIdentity,
    previous_sibling_id: Option<String>,
}

#[derive(Clone)]
struct TaskMoveExpectation {
    source: TaskSelectionIdentity,
    destination_task_list_id: String,
    source_task: GoogleTask,
}

#[derive(Clone)]
struct VerifiedTaskMove {
    source: TaskSelectionIdentity,
    destination: GoogleTask,
}

struct PendingMutationRecovery {
    operation: Option<GoogleOperation>,
    result: Option<GoogleMutationResult>,
    verified_move: Option<VerifiedTaskMove>,
}

#[derive(Clone)]
struct EventMoveExpectation {
    identity: CalendarEventIdentity,
    start: EventTimeDraft,
    end: EventTimeDraft,
}

/// Drawn only while the exact Google read-back is outstanding. The verified
/// workspace, disk cache, reminders, and editor never consume this snapshot.
struct EventMovePreview {
    expected: EventMoveExpectation,
    display_snapshot: WorkspaceSnapshot,
}

impl EventMovePreview {
    fn new(
        expected: EventMoveExpectation,
        existing: &CalendarEvent,
        snapshot: &WorkspaceSnapshot,
    ) -> Self {
        let mut moved = existing.clone();
        moved.start = optimistic_event_time(&expected.start);
        moved.end = optimistic_event_time(&expected.end);
        let mut display_snapshot =
            CalendarRangeCache::applying(Some(&moved), &expected.identity, snapshot);
        // The target may be in a different visible range than the source.
        // Keep exactly one composite identity in the fallback active list.
        display_snapshot
            .events
            .retain(|event| event.identity() != expected.identity);
        display_snapshot.events.push(moved);
        Self {
            expected,
            display_snapshot,
        }
    }
}

#[derive(Clone)]
struct EventSaveExpectation {
    identity: Option<CalendarEventIdentity>,
    calendar_id: String,
    summary: String,
    start: EventTimeDraft,
    end: EventTimeDraft,
    local_reminder_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug)]
enum EventReminderOperation {
    Schedule,
    Cancel {
        identity: CalendarEventIdentity,
        remove_metadata: bool,
        restore_on_failure: Option<LocalEventReminderRecord>,
        feedback: Option<&'static str>,
    },
    CancelBeforeSchedule {
        request: NotificationRequest,
    },
}

#[derive(Clone, Debug)]
enum TaskReminderOperationKind {
    CancelBeforeSchedule {
        request: NotificationRequest,
    },
    Schedule,
    Cancel {
        remove_metadata: bool,
        feedback: Option<&'static str>,
    },
    FinishMoveMigration {
        migration: LocalTaskMetadataMigration,
    },
}

#[derive(Clone, Debug)]
enum TaskReminderObservation {
    Present(Box<GoogleTask>),
    Failed,
}

struct TaskListSaveExpectation {
    identity: Option<String>,
    title: String,
}

#[derive(Clone, Debug)]
enum SelectedResource {
    Event(CalendarEventIdentity),
    Task(TaskSelectionIdentity),
}

#[derive(Clone)]
struct GoogleTransportSession {
    kind: GoogleTransportKind,
    executor: Arc<GoogleTransportRuntime>,
    mutation_namespace: String,
    journal: Arc<FileMutationJournalStore>,
}

#[derive(Clone, Copy)]
enum GoogleTransportSetupError {
    GwsExecutableUnavailable,
    LegacyMutationPending,
    MutationJournalUnavailable,
}

impl GoogleTransportSetupError {
    const fn message(self) -> &'static str {
        match self {
            Self::GwsExecutableUnavailable => {
                "Не удалось найти исполняемый gws. Проверьте абсолютный путь в настройках."
            }
            Self::LegacyMutationPending => {
                "В предыдущей версии есть незавершённое изменение Google. Сверьте его в старой версии перед продолжением."
            }
            Self::MutationJournalUnavailable => {
                "Не удалось открыть журнал изменений для выбранного подключения."
            }
        }
    }
}

fn gws_profile_namespace() -> String {
    use std::fmt::Write as FmtWrite;

    let hash = digest(&SHA256, b"g-calendar:transport-profile:gws");
    let mut namespace = String::with_capacity(64);
    for byte in hash.as_ref() {
        let _ = write!(namespace, "{byte:02x}");
    }
    namespace
}

fn legacy_mutation_journal_may_exist_at(home: Option<&std::path::Path>) -> bool {
    let Some(home) = home.filter(|home| home.is_absolute()) else {
        return true;
    };
    pending_journal_file_may_exist(
        &crate::runtime_paths::swift_support_root(home).join("pending-verification.json"),
    )
}

fn legacy_mutation_journal_may_exist() -> bool {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    legacy_mutation_journal_may_exist_at(home.as_deref())
}

fn product_transport_for(transport: GoogleTransportKind) -> ProductTransport {
    match transport {
        GoogleTransportKind::Rest => ProductTransport::GoogleRest,
        GoogleTransportKind::Gws => ProductTransport::Gws,
    }
}

fn pending_journal_file_may_exist(path: &std::path::Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

fn profile_pending_journal_may_exist(root: &std::path::Path) -> bool {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) => return error.kind() != std::io::ErrorKind::NotFound,
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let Ok(file_type) = entry.file_type() else {
            return true;
        };
        if file_type.is_symlink() {
            return true;
        }
        if !file_type.is_dir() {
            continue;
        }
        if pending_journal_file_may_exist(&entry.path().join("pending-verification.json")) {
            return true;
        }
    }
    false
}

fn any_pending_google_mutation_journal_may_exist(home: Option<&std::path::Path>) -> bool {
    let Some(home) = home.filter(|home| home.is_absolute()) else {
        return true;
    };
    let swift = crate::runtime_paths::swift_support_root(home);
    let rust = crate::runtime_paths::rust_support_root(home);
    legacy_mutation_journal_may_exist_at(Some(home))
        || profile_pending_journal_may_exist(&swift.join("rest"))
        || profile_pending_journal_may_exist(&rust.join("rest"))
        || profile_pending_journal_may_exist(&rust.join("gws"))
}

fn build_transport_session(
    kind: GoogleTransportKind,
    preferences: &GoogleTransportPreferences,
    configuration: Option<&GoogleOAuthClientConfiguration>,
    credential: Option<&GoogleOAuthCredential>,
    http: Arc<dyn GoogleHttpClient>,
    diagnostics: Option<Arc<DiagnosticsLogger>>,
) -> Result<Option<GoogleTransportSession>, GoogleTransportSetupError> {
    if legacy_mutation_journal_may_exist() {
        return Err(GoogleTransportSetupError::LegacyMutationPending);
    }
    let (executor, mutation_namespace, journal) = match kind {
        GoogleTransportKind::Rest => {
            let (Some(configuration), Some(credential)) = (configuration, credential) else {
                return Ok(None);
            };
            let namespace = account_namespace(configuration.client_id(), &credential.subject);
            let Some(home) = std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .filter(|path| path.is_absolute())
            else {
                return Err(GoogleTransportSetupError::MutationJournalUnavailable);
            };
            let swift_journal = crate::runtime_paths::swift_support_root(&home)
                .join("rest")
                .join(&namespace)
                .join("pending-verification.json");
            if pending_journal_file_may_exist(&swift_journal) {
                return Err(GoogleTransportSetupError::LegacyMutationPending);
            }
            let journal = FileMutationJournalStore::application_account(&namespace)
                .map_err(|_| GoogleTransportSetupError::MutationJournalUnavailable)?;
            (
                GoogleTransportRuntime::new_rest(http, configuration.clone(), credential.clone()),
                namespace,
                journal,
            )
        }
        GoogleTransportKind::Gws => {
            let executable = GwsExecutableResolver::new()
                .resolve(preferences.gws_executable())
                .map_err(|_| GoogleTransportSetupError::GwsExecutableUnavailable)?;
            let namespace = gws_profile_namespace();
            let journal = FileMutationJournalStore::application_gws_profile(&namespace)
                .map_err(|_| GoogleTransportSetupError::MutationJournalUnavailable)?;
            let runtime = GoogleTransportRuntime::new_gws(executable);
            let runtime = match diagnostics {
                Some(diagnostics) => runtime.with_diagnostics(diagnostics),
                None => runtime,
            };
            (runtime, namespace, journal)
        }
    };
    Ok(Some(GoogleTransportSession {
        kind,
        executor: Arc::new(executor),
        mutation_namespace,
        journal: Arc::new(journal),
    }))
}

/// A cancellation flag shared by the UI and one background operation.
pub struct OperationCancellation(AtomicBool);

impl OperationCancellation {
    fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl ReadCancellation for OperationCancellation {
    fn check(&self) -> Result<(), CancellationError> {
        if self.0.load(Ordering::SeqCst) {
            Err(CancellationError)
        } else {
            Ok(())
        }
    }

    fn wait_for_retry(&self, duration: Duration) -> Result<(), CancellationError> {
        let deadline = std::time::Instant::now() + duration;
        while std::time::Instant::now() < deadline {
            self.check()?;
            thread::sleep(
                deadline
                    .saturating_duration_since(std::time::Instant::now())
                    .min(Duration::from_millis(25)),
            );
        }
        self.check()
    }
}

pub struct CalendarApp {
    demo_mode: bool,
    startup_check_pending: bool,
    product_ui: ProductUiState,
    app_preferences: AppPreferences,
    app_preferences_storage: Box<dyn AppPreferencesStorage>,
    shortcut_preferences_storage: Box<dyn WorkspaceShortcutPreferencesStorage>,
    diagnostics_preferences_storage: Box<dyn DiagnosticsPreferencesStorage>,
    startup_preferences_storage: Box<dyn StartupPreferencesStorage>,
    #[cfg(target_vendor = "apple")]
    native_updater: Option<crate::macos_updates::NativeUpdater>,
    google_transport_preferences: GoogleTransportPreferences,
    google_transport_preferences_storage: Box<dyn GoogleTransportPreferencesStorage>,
    login_item_service: Box<dyn LoginItemServicing>,
    active_transport: GoogleTransportKind,
    transport_session: Option<GoogleTransportSession>,
    diagnostics: Option<Arc<DiagnosticsLogger>>,
    egui_context: egui::Context,
    snapshot: WorkspaceSnapshot,
    snapshot_store: Arc<dyn SnapshotStoring>,
    snapshot_persistence_available: bool,
    task_preferences: TaskWorkspacePreferences,
    task_preferences_store: Option<FileTaskPreferencesStore>,
    notification_preferences: NotificationPreferences,
    notification_preferences_store: Option<FileNotificationPreferencesStore>,
    notification_center: Rc<dyn NotificationCenter>,
    automatic_notification_generation: u64,
    automatic_notification_refresh_in_flight: bool,
    automatic_notification_last_refresh: Option<std::time::Instant>,
    automatic_notification_cancellation: Option<Arc<OperationCancellation>>,
    task_metadata_store: Option<Arc<dyn LocalTaskMetadataStoring>>,
    task_reminder_generation: u64,
    event_reminder_store: Option<Arc<dyn LocalEventReminderStoring>>,
    event_reminder_generation: u64,
    secrets: Arc<dyn SecretStoring>,
    http: Arc<dyn GoogleHttpClient>,
    configuration: Option<GoogleOAuthClientConfiguration>,
    importing_oauth_configuration: bool,
    credential: Option<GoogleOAuthCredential>,
    identity: Option<String>,
    status: WorkspaceUiStatus,
    feedback: Option<String>,
    selected_resource: Option<SelectedResource>,
    time_zone: Tz,
    sender: Sender<BackgroundMessage>,
    receiver: Receiver<BackgroundMessage>,
    generation: u64,
    sign_in_cancellation: Option<Arc<OperationCancellation>>,
    refresh_cancellation: Option<Arc<OperationCancellation>>,
    mutation_recovery_complete: bool,
    mutation_recovery_in_progress: bool,
    mutation_in_flight: bool,
    refresh_after_mutation: bool,
    pending_task_save_recovery: Option<TaskSaveExpectation>,
    pending_task_completion_recovery: Option<TaskCompletionExpectation>,
    pending_task_delete_recovery: Option<TaskSelectionIdentity>,
    pending_completed_task_deletes_recovery: Option<Vec<TaskSelectionIdentity>>,
    pending_task_ordering_recovery: Option<(MutationAction, MutationExpectation)>,
    pending_event_save_recovery: Option<EventSaveExpectation>,
    event_move_preview: Option<EventMovePreview>,
    pending_event_delete_recovery: Option<CalendarEventIdentity>,
    pending_task_list_save_recovery: Option<TaskListSaveExpectation>,
    pending_task_list_delete_recovery: Option<String>,
}

#[derive(Default)]
struct DemoStartupPreferencesStorage {
    completed: bool,
}

impl StartupPreferencesStorage for DemoStartupPreferencesStorage {
    fn completed(&self) -> bool {
        self.completed
    }

    fn automatic_updates_enabled(&self) -> bool {
        false
    }

    fn save_automatic_updates_enabled(&mut self, _enabled: bool) -> bool {
        true
    }

    fn mark_completed(&mut self) -> bool {
        self.completed = true;
        true
    }
}

#[derive(Default)]
struct DemoGoogleTransportPreferencesStorage {
    preferences: GoogleTransportPreferences,
}

impl GoogleTransportPreferencesStorage for DemoGoogleTransportPreferencesStorage {
    fn load(&self) -> GoogleTransportPreferences {
        self.preferences.clone()
    }

    fn save_requested_transport(&mut self, transport: GoogleTransportKind) -> bool {
        self.preferences.set_requested_transport(transport);
        true
    }

    fn save_gws_executable(&mut self, executable: &GwsExecutablePreference) -> bool {
        self.preferences
            .set_gws_executable_path(executable.as_user_defaults_value())
            .is_ok()
    }
}

#[derive(Default)]
struct DemoDiagnosticsPreferencesStorage {
    enabled: bool,
}

impl DiagnosticsPreferencesStorage for DemoDiagnosticsPreferencesStorage {
    fn enabled(&self) -> bool {
        self.enabled
    }

    fn save_enabled(&mut self, enabled: bool) -> bool {
        self.enabled = enabled;
        true
    }
}

#[derive(Default)]
struct DemoWorkspaceShortcutPreferencesStorage {
    settings: WorkspaceShortcutSettings,
}

impl WorkspaceShortcutPreferencesStorage for DemoWorkspaceShortcutPreferencesStorage {
    fn load(&self) -> WorkspaceShortcutSettings {
        self.settings.clone()
    }

    fn save(&mut self, settings: &WorkspaceShortcutSettings) -> bool {
        self.settings = settings.clone();
        true
    }
}

/// A deny-by-default HTTP adapter used only by the isolated demo runtime.
/// No demo path constructs a Google executor, but this boundary also prevents
/// an accidental request from reaching the network if one is added later.
#[derive(Default)]
struct DisabledDemoGoogleHttp;

impl GoogleHttpClient for DisabledDemoGoogleHttp {
    fn send(
        &self,
        _request: &crate::google_runner::GoogleHttpRequest,
        _output_limit: usize,
        _cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<crate::google_runner::GoogleHttpResponse, HttpFailure> {
        Err(HttpFailure::Network)
    }
}

fn demo_workspace_snapshot(now: DateTime<Utc>, time_zone: Tz) -> WorkspaceSnapshot {
    let local_date = now.with_timezone(&time_zone).date_naive();
    let today = DateOnly::from_ymd(local_date.year(), local_date.month(), local_date.day())
        .expect("the current local date is valid");
    let tomorrow = today
        .checked_add_days(1)
        .expect("the next local date is valid");
    let timed_start = now.with_timezone(&time_zone).to_rfc3339();
    let timed_end = (now + ChronoDuration::minutes(45))
        .with_timezone(&time_zone)
        .to_rfc3339();
    let overlap_start = (now + ChronoDuration::minutes(15))
        .with_timezone(&time_zone)
        .to_rfc3339();
    let overlap_end = (now + ChronoDuration::minutes(60))
        .with_timezone(&time_zone)
        .to_rfc3339();
    let next_month = local_date
        .with_day(1)
        .and_then(|first| first.checked_add_months(chrono::Months::new(1)))
        .expect("the next calendar month is valid");
    let last_day = next_month.pred_opt().expect("last day of this month");
    let first_two_days = next_month.succ_opt().expect("second day of next month");

    let calendar = crate::domain::CalendarInfo::from_api_json(
        r##"{"id":"demo-calendar","summary":"Демо-календарь","accessRole":"owner","timeZone":"Europe/Moscow","backgroundColor":"#4285F4"}"##,
    )
    .expect("static demo calendar is valid");
    let events = vec![
        CalendarEvent::decode_api(
            &serde_json::json!({
                "id": "demo-timed-event",
                "summary": "Демо-встреча",
                "start": {"dateTime": timed_start, "timeZone": time_zone.to_string()},
                "end": {"dateTime": timed_end, "timeZone": time_zone.to_string()},
                "status": "confirmed"
            }),
            &calendar.id,
        )
        .expect("static demo event is valid"),
        CalendarEvent::decode_api(
            &serde_json::json!({
                "id": "demo-all-day-event",
                "summary": "Демо · весь день",
                "start": {"date": today.to_string()},
                "end": {"date": tomorrow.to_string()},
                "status": "confirmed"
            }),
            &calendar.id,
        )
        .expect("static demo all-day event is valid"),
        CalendarEvent::decode_api(
            &serde_json::json!({
                "id": "demo-overlap-event",
                "summary": "Демо-планирование",
                "start": {"dateTime": overlap_start},
                "end": {"dateTime": overlap_end},
                "status": "confirmed"
            }),
            &calendar.id,
        )
        .expect("static overlapping event is valid"),
        CalendarEvent::decode_api(
            &serde_json::json!({
                "id": "demo-month-boundary",
                "summary": "Демо · переход между месяцами",
                "start": {"date": last_day.to_string()},
                "end": {"date": first_two_days.to_string()},
                "status": "confirmed"
            }),
            &calendar.id,
        )
        .expect("static month-boundary event is valid"),
    ];
    let task_lists = [
        ("demo-tasks", "Работа"),
        ("demo-personal", "Личное"),
        ("demo-project", "Проекты"),
    ]
    .into_iter()
    .map(|(id, title)| {
        TaskList::decode_api(&serde_json::json!({"id": id, "title": title}))
            .expect("static demo board is valid")
    })
    .collect();
    let tasks = [
        (
            "demo-tasks",
            "demo-task-today",
            "Проверить недельный календарь",
            Some(today.to_string()),
            "needsAction",
        ),
        (
            "demo-personal",
            "demo-task-no-date",
            "Подобрать упражнения и подготовить расписание на следующую неделю",
            None,
            "needsAction",
        ),
        (
            "demo-project",
            "demo-task-completed",
            "Подготовить макет нового экрана",
            Some(today.to_string()),
            "completed",
        ),
        (
            "demo-project",
            "demo-task-project",
            "Разобрать идеи и составить план реализации",
            Some(tomorrow.to_string()),
            "needsAction",
        ),
        (
            "demo-personal",
            "demo-task-personal",
            "Запланировать прогулку",
            Some(tomorrow.to_string()),
            "needsAction",
        ),
    ]
    .into_iter()
    .map(|(list_id, id, title, due, status)| {
        let mut value = serde_json::json!({"id": id, "title": title, "status": status});
        if let Some(due) = due {
            value["due"] = serde_json::Value::String(format!("{due}T00:00:00.000Z"));
        }
        GoogleTask::decode_api(&value, list_id).expect("static demo task is valid")
    })
    .collect();

    let range = CalendarDatePolicy::range_containing(
        now,
        crate::calendar_ranges::CalendarPresentationMode::Week,
        time_zone,
        2,
    )
    .expect("the current demo week is valid");
    let coverage = crate::workspace_snapshot::CalendarRangeCoverage::from_range(&range);
    let entry = crate::workspace_snapshot::CalendarRangeCacheEntry {
        coverage: coverage.clone(),
        calendar_ids: vec![calendar.id.clone()],
        events: events.clone(),
        fetched_at: now,
        last_used_at: now,
    };
    WorkspaceSnapshot {
        calendars: vec![calendar],
        events,
        task_lists,
        tasks,
        fetched_at: now,
        calendar_coverage: Some(coverage),
        calendar_fetched_at: Some(now),
        tasks_fetched_at: Some(now),
        calendar_metadata_fetched_at: Some(now),
        calendar_range_entries: Some(vec![entry]),
    }
}

/// Deterministic appointment times within the present local week for rendered
/// comparison: no clock-dependent positions and no changes to demo/test data.
fn visual_demo_snapshot(now: DateTime<Utc>, time_zone: Tz) -> WorkspaceSnapshot {
    use crate::domain::CalendarInfo;
    use crate::workspace_snapshot::{CalendarRangeCacheEntry, CalendarRangeCoverage};
    use chrono::TimeZone;

    let mut snapshot = demo_workspace_snapshot(now, time_zone);
    let today = now.with_timezone(&time_zone).date_naive();
    let monday = today - ChronoDuration::days(i64::from(today.weekday().num_days_from_monday()));
    let fixture_calendar = |id: &str, title: &str, color: &str| CalendarInfo {
        id: id.to_owned(),
        title: title.to_owned(),
        access_role: "owner".to_owned(),
        time_zone_id: Some(time_zone.to_string()),
        color_hex: Some(color.to_owned()),
        default_reminders: Some(Vec::new()),
    };
    snapshot.calendars = vec![
        fixture_calendar("visual-projects", "Проекты", "#1a73e8"),
        fixture_calendar("visual-work", "Работа", "#137333"),
        fixture_calendar("visual-personal", "Личное", "#7b42a3"),
    ];
    snapshot.events.retain(CalendarEvent::is_all_day);
    for event in &mut snapshot.events {
        event.calendar_id = "visual-projects".to_owned();
    }
    let fixtures = [
        ("visual-projects", "План недели", 0, (9, 0), (10, 0)),
        ("visual-work", "Команда · статус", 1, (10, 0), (11, 0)),
        ("visual-projects", "Макет интерфейса", 1, (10, 15), (11, 30)),
        ("visual-personal", "Встреча", 1, (10, 35), (11, 20)),
        ("visual-work", "Прогон тестов", 2, (11, 0), (12, 0)),
        ("visual-projects", "Сравнение версий", 2, (14, 0), (16, 0)),
        ("visual-personal", "Тренировка", 3, (15, 30), (17, 0)),
        ("visual-work", "Итоги недели", 4, (13, 0), (14, 0)),
        ("visual-personal", "Чтение", 5, (11, 30), (12, 30)),
    ];
    for (index, (calendar, title, offset, start, end)) in fixtures.into_iter().enumerate() {
        let local = monday + ChronoDuration::days(offset);
        let stamp = |(hour, minute)| {
            local
                .and_hms_opt(hour, minute, 0)
                .and_then(|date| time_zone.from_local_datetime(&date).earliest())
                .map(|date| date.to_rfc3339())
        };
        let (Some(start), Some(end)) = (stamp(start), stamp(end)) else {
            continue;
        };
        let event = CalendarEvent::decode_api(
            &serde_json::json!({
                "id": format!("visual-event-{index}"),
                "summary": title,
                "start": {"dateTime": start},
                "end": {"dateTime": end},
                "status": "confirmed",
            }),
            calendar,
        )
        .expect("static visual fixture is valid");
        snapshot.events.push(event);
    }
    if let Some(range) =
        CalendarDatePolicy::range_containing(now, CalendarPresentationMode::Month, time_zone, 2)
    {
        let coverage = CalendarRangeCoverage::from_range(&range);
        snapshot.calendar_coverage = Some(coverage.clone());
        snapshot.calendar_range_entries = Some(vec![CalendarRangeCacheEntry {
            coverage,
            calendar_ids: snapshot
                .calendars
                .iter()
                .map(|calendar| calendar.id.clone())
                .collect(),
            events: snapshot.events.clone(),
            fetched_at: now,
            last_used_at: now,
        }]);
    }
    snapshot
}

fn visual_demo_editor_fixture(
    snapshot: &WorkspaceSnapshot,
) -> Option<(&CalendarEvent, &crate::domain::CalendarInfo)> {
    let event = snapshot
        .events
        .iter()
        .find(|event| event.id == "visual-event-1")?;
    let calendar = snapshot
        .calendars
        .iter()
        .find(|calendar| calendar.id == event.calendar_id)?;
    Some((event, calendar))
}

struct LoginItemSettingsDisplay {
    enabled: bool,
    available: bool,
    approval_required: bool,
    status: String,
}

fn login_item_settings_display(service: &dyn LoginItemServicing) -> LoginItemSettingsDisplay {
    match service.status() {
        Ok(status) => LoginItemSettingsDisplay {
            enabled: status.is_registered(),
            available: true,
            approval_required: status.requires_approval(),
            status: status.message().to_owned(),
        },
        Err(LoginItemError::Unsupported) => LoginItemSettingsDisplay {
            enabled: false,
            available: false,
            approval_required: false,
            status: "Автозапуск недоступен в этом режиме.".to_owned(),
        },
        Err(error) => LoginItemSettingsDisplay {
            enabled: false,
            available: false,
            approval_required: false,
            status: login_item_error_message("Не удалось проверить запуск при входе", error),
        },
    }
}

fn login_item_error_message(action: &str, error: LoginItemError) -> String {
    match error {
        LoginItemError::Unsupported => format!("{action}: функция недоступна в этом режиме."),
        LoginItemError::OperatingSystem(code) => format!("{action} (код {code})."),
    }
}

impl CalendarApp {
    pub fn new(creation_context: &eframe::CreationContext<'_>) -> Self {
        Self::new_with_startup_check(creation_context, false)
    }

    /// The optional check reports readiness without private resources and
    /// leaves notifications and login items untouched on the verification run.
    pub fn new_with_startup_check(
        creation_context: &eframe::CreationContext<'_>,
        startup_check: bool,
    ) -> Self {
        Self::new_with_oauth_configuration(creation_context, startup_check, None)
    }

    /// The caller explicitly selected a desktop OAuth JSON file for repair.
    /// This does not persist the configuration or begin authorization.
    pub fn new_with_oauth_configuration(
        creation_context: &eframe::CreationContext<'_>,
        startup_check: bool,
        imported: Option<GoogleOAuthClientConfiguration>,
    ) -> Self {
        if crate::runtime_paths::prepare_rust_support_root().is_err() {
            if startup_check {
                eprintln!("g-calendar startup check: local-storage-unavailable");
            }
            let mut app = Self::new_demo(creation_context);
            app.snapshot = WorkspaceSnapshot::empty();
            app.status = WorkspaceUiStatus::Failed;
            app.feedback =
                Some("Не удалось создать локальное хранилище. Данные не изменены.".to_owned());
            return app;
        }
        if !startup_check {
            crate::runtime_paths::migrate_legacy_settings();
        }
        let app_preferences_storage: Box<dyn AppPreferencesStorage> =
            Box::new(MacOSUserDefaultsPreferences::default());
        let app_preferences = AppPreferences::load(app_preferences_storage.as_ref());
        let startup_preferences_storage: Box<dyn StartupPreferencesStorage> =
            Box::new(LegacyStartupPreferencesStorage);
        let startup_preferences_completed = startup_preferences_storage.completed();
        let automatic_updates_enabled = startup_preferences_storage.automatic_updates_enabled();
        let google_transport_preferences_storage: Box<dyn GoogleTransportPreferencesStorage> =
            Box::new(LegacyGoogleTransportPreferencesStorage);
        let google_transport_preferences = google_transport_preferences_storage.load();
        let active_transport = google_transport_preferences.requested_transport();
        let shortcut_preferences_storage: Box<dyn WorkspaceShortcutPreferencesStorage> =
            Box::new(LegacyWorkspaceShortcutPreferencesStorage);
        let workspace_shortcuts = shortcut_preferences_storage.load();
        crate::ui_typography::install(&creation_context.egui_ctx);
        creation_context
            .egui_ctx
            .set_visuals_of(egui::Theme::Light, visuals_for_theme(egui::Theme::Light));
        creation_context
            .egui_ctx
            .set_visuals_of(egui::Theme::Dark, visuals_for_theme(egui::Theme::Dark));
        creation_context
            .egui_ctx
            .set_theme(appearance_theme_preference(app_preferences.appearance));

        let diagnostics_preferences_storage: Box<dyn DiagnosticsPreferencesStorage> =
            Box::new(LegacyDiagnosticsPreferencesStorage);
        let diagnostics_enabled = diagnostics_preferences_storage.enabled();
        let diagnostics = DiagnosticsLogger::application_default(diagnostics_enabled)
            .ok()
            .map(Arc::new);
        if let Some(logger) = &diagnostics {
            logger.record(DiagnosticEvent::Launch, None, None, None);
        }

        let (sender, receiver) = mpsc::channel();
        let secrets: Arc<dyn SecretStoring> = Arc::new(
            GoogleKeychainSecretStore::with_diagnostics(diagnostics.as_ref().map(Arc::clone)),
        );
        let base_http: Arc<dyn GoogleHttpClient> = Arc::new(GoogleURLSessionHTTPClient::new());
        let http: Arc<dyn GoogleHttpClient> = match &diagnostics {
            Some(logger) => Arc::new(DiagnosticGoogleHttpClient::new(
                Arc::clone(&base_http),
                Arc::clone(logger),
            )),
            None => base_http,
        };
        let time_zone = local_time_zone().unwrap_or(Tz::UTC);

        let saved_profile = if active_transport == GoogleTransportKind::Rest {
            saved_rust_or_legacy_profile(
                secrets.as_ref(),
                &ReadOnlyPreviewKeychain::new(false),
                crate::macos_preferences::swift_login_borrow_allowed(),
            )
        } else {
            Ok(None)
        };
        let saved_profile_unavailable = saved_profile.is_err();
        let (mut configuration, credential, borrowed_legacy) = match saved_profile {
            Ok(Some((profile, borrowed))) => (
                Some(profile.configuration),
                Some(profile.credential),
                borrowed,
            ),
            _ => (
                load_configuration(secrets.as_ref())
                    .ok()
                    .flatten()
                    .or_else(bundled_configuration),
                None,
                false,
            ),
        };
        let import_requested = imported.is_some();
        let importing_oauth_configuration = if let Some(imported) = imported {
            let allowed = !startup_check
                && active_transport == GoogleTransportKind::Rest
                && credential.is_none()
                && !saved_profile_unavailable
                && bundled_configuration().is_some_and(|bundled| {
                    GoogleAuthorizationPersistence::can_import_same_client(
                        &imported,
                        &bundled,
                        secrets.as_ref(),
                    )
                    .is_ok()
                });
            if allowed {
                configuration = Some(imported);
            }
            allowed
        } else {
            false
        };
        let rest_identity = credential
            .as_ref()
            .map(|credential| account_namespace(&credential.client_id, &credential.subject));
        let transport_session_result = build_transport_session(
            active_transport,
            &google_transport_preferences,
            configuration.as_ref(),
            credential.as_ref(),
            Arc::clone(&http),
            diagnostics.as_ref().map(Arc::clone),
        );
        let (transport_session, transport_setup_error) = match transport_session_result {
            Ok(session) => (session, None),
            Err(error) => (None, Some(error)),
        };
        let identity = if active_transport == GoogleTransportKind::Gws {
            Some(gws_profile_namespace())
        } else {
            rest_identity
        };
        let (snapshot_store, snapshot_persistence_available) =
            profile_snapshot_store_for_transport(active_transport, identity.as_deref());
        let task_preferences_store = if active_transport == GoogleTransportKind::Gws {
            FileTaskPreferencesStore::application_gws_profile(&gws_profile_namespace()).ok()
        } else {
            FileTaskPreferencesStore::application_rest_profile(identity.as_deref()).ok()
        };
        let notification_preferences_store = if active_transport == GoogleTransportKind::Gws {
            FileNotificationPreferencesStore::application_gws_profile(&gws_profile_namespace()).ok()
        } else {
            FileNotificationPreferencesStore::application_rest_profile(identity.as_deref()).ok()
        };
        let legacy_notification_profile = if active_transport == GoogleTransportKind::Gws {
            None
        } else {
            identity.as_deref()
        };
        let legacy_notification_preference =
            legacy_automatic_notifications_enabled(legacy_notification_profile);
        // A parallel build starts with notifications off to avoid duplicates
        // from the installed Swift app. An explicit Rust preference still wins.
        let mut notification_preferences = notification_preferences_store
            .as_ref()
            .map(|store| {
                store.load_or_import_legacy(legacy_notification_preference.or(Some(false)))
            })
            .unwrap_or(NotificationPreferences {
                automatic_notifications_enabled: false,
            });
        if startup_check {
            notification_preferences.automatic_notifications_enabled = false;
        }
        let local_metadata_import_failed = !startup_check
            && identity.as_deref().is_some_and(|namespace| {
                crate::runtime_paths::migrate_legacy_profile_metadata(namespace, active_transport)
                    .is_err()
            });
        let task_metadata_store =
            profile_task_metadata_store(active_transport, identity.as_deref());
        let event_reminder_store =
            profile_event_reminder_store(active_transport, identity.as_deref());
        let legacy_task_preferences = if active_transport == GoogleTransportKind::Gws {
            legacy_task_preferences(None)
        } else {
            legacy_task_preferences(identity.as_deref())
        };
        let task_preferences = task_preferences_store
            .as_ref()
            .map(|store| {
                store.load_or_import_legacy_with_presentation(
                    legacy_task_preferences.as_deref(),
                    crate::macos_preferences::legacy_task_presentation(),
                )
            })
            .unwrap_or_default();
        let snapshot = snapshot_store
            .load()
            .unwrap_or_else(WorkspaceSnapshot::empty);
        let favorite_task_ids_result = read_profile_favorite_task_ids(
            identity.as_deref(),
            task_metadata_store
                .as_ref()
                .map(|store| store.as_ref() as &dyn LocalTaskMetadataStoring),
            &snapshot,
        );
        let favorite_load_failed = favorite_task_ids_result.is_err();
        let favorite_task_ids = favorite_task_ids_result.unwrap_or_default();
        let mut product_ui = ProductUiState::default();
        product_ui.set_theme(creation_context.egui_ctx.theme());
        product_ui.restore_workspace_shortcuts(workspace_shortcuts);
        product_ui.set_startup_preferences_open(
            active_transport == GoogleTransportKind::Rest
                && credential.is_some()
                && !borrowed_legacy
                && !startup_check
                && !startup_preferences_completed,
        );
        product_ui.set_onboarding_status(if importing_oauth_configuration {
            "Конфигурация Google подготовлена. Будет сохранена только после успешного входа."
        } else if import_requested {
            "Импорт конфигурации отклонён. Сохранённое подключение не изменено."
        } else if saved_profile_unavailable {
            "Не удалось прочитать сохранённый вход. Разрешите чтение в Связке ключей или войдите в Календарь."
        } else if configuration.is_some() {
            "После входа загрузим ваши календари и задачи."
        } else {
            "Не удалось подготовить безопасную конфигурацию Google OAuth."
        });
        product_ui.set_sign_in_available(
            active_transport == GoogleTransportKind::Rest
                && configuration.is_some()
                && (!import_requested || importing_oauth_configuration),
        );
        let transport_status = match transport_setup_error {
            Some(error) => error.message(),
            None if active_transport == GoogleTransportKind::Gws => "Используется выбранный gws.",
            None => "Используется подключение аккаунта Google.",
        };
        let gws_executable_path = google_transport_preferences
            .gws_executable()
            .as_user_defaults_value()
            .unwrap_or_default();
        product_ui.restore_google_transport_settings(
            product_transport_for(active_transport),
            gws_executable_path,
            transport_status,
        );
        if active_transport == GoogleTransportKind::Gws && transport_setup_error.is_some() {
            product_ui.set_settings_open(true);
        }
        let login_item_service: Box<dyn LoginItemServicing> = if startup_check {
            Box::new(DisabledLoginItemService)
        } else {
            Box::new(MacOSLoginItemService)
        };
        let login_item_display = login_item_settings_display(login_item_service.as_ref());
        #[cfg(target_vendor = "apple")]
        let native_updater = (!startup_check)
            .then(crate::macos_updates::NativeUpdater::install)
            .flatten();
        #[cfg(target_vendor = "apple")]
        let has_updater = native_updater.is_some();
        #[cfg(not(target_vendor = "apple"))]
        let has_updater = false;
        product_ui.restore_updater_settings(
            automatic_updates_enabled,
            has_updater,
            false,
            format!("Версия {}", env!("CARGO_PKG_VERSION")),
            if has_updater {
                "Проверка обновлений доступна после настройки."
            } else {
                "Обновления недоступны в этой сборке."
            },
        );
        product_ui.restore_login_item_settings(
            login_item_display.enabled,
            login_item_display.available,
            login_item_display.status.clone(),
        );
        product_ui.set_login_item_state(
            false,
            login_item_display.approval_required,
            login_item_display.status,
        );
        let diagnostic_status = if diagnostics.is_some() {
            if diagnostics_enabled {
                "Логи сохраняются только на этом Mac."
            } else {
                "Логирование отключено."
            }
        } else {
            "Не удалось инициализировать локальные логи."
        };
        product_ui.restore_diagnostics_settings(diagnostics_enabled, diagnostic_status);
        product_ui.restore_visible_calendar_ids(None, &snapshot);
        product_ui.restore_task_preferences(task_preferences.clone());
        product_ui.restore_favorite_task_ids(favorite_task_ids);
        product_ui.restore_automatic_notification_preferences(
            notification_preferences.automatic_notifications_enabled,
            "Уведомления macOS ещё не проверены.",
        );
        let status = if active_transport == GoogleTransportKind::Gws {
            if transport_session.is_some() {
                WorkspaceUiStatus::Loading
            } else {
                WorkspaceUiStatus::Failed
            }
        } else if credential.is_some() {
            WorkspaceUiStatus::Loading
        } else if configuration.is_some() {
            WorkspaceUiStatus::SetupRequired
        } else {
            WorkspaceUiStatus::Failed
        };
        let mutation_recovery_complete = transport_session.is_none();

        let mut feedback = (!snapshot_persistence_available)
            .then(|| "Локальный снимок не сохранится после закрытия приложения.".to_owned());
        if local_metadata_import_failed {
            feedback = Some("Не удалось перенести локальные напоминания или избранное из предыдущей версии. Исходные данные сохранены.".to_owned());
        }
        if favorite_load_failed {
            feedback = Some("Не удалось загрузить локальное избранное задач.".to_owned());
        }
        if let Some(error) = transport_setup_error {
            feedback = Some(error.message().to_owned());
        }

        let startup_check_pending = startup_check && transport_session.is_some();
        if startup_check && !startup_check_pending {
            eprintln!("g-calendar startup check: saved-session-unavailable");
        }
        let mut app = Self {
            demo_mode: false,
            startup_check_pending,
            product_ui,
            app_preferences,
            app_preferences_storage,
            startup_preferences_storage,
            #[cfg(target_vendor = "apple")]
            native_updater,
            google_transport_preferences,
            google_transport_preferences_storage,
            login_item_service,
            active_transport,
            transport_session,
            shortcut_preferences_storage,
            diagnostics_preferences_storage,
            diagnostics,
            egui_context: creation_context.egui_ctx.clone(),
            snapshot,
            snapshot_store,
            snapshot_persistence_available,
            task_preferences,
            task_preferences_store,
            notification_preferences,
            notification_preferences_store,
            notification_center: if startup_check {
                Rc::new(crate::macos_notifications::MemoryNotificationCenter::default())
            } else {
                Rc::new(MacOSNotificationCenter::current())
            },
            automatic_notification_generation: 0,
            automatic_notification_refresh_in_flight: false,
            automatic_notification_last_refresh: None,
            automatic_notification_cancellation: None,
            task_metadata_store,
            task_reminder_generation: 0,
            event_reminder_store,
            event_reminder_generation: 0,
            secrets,
            http,
            configuration,
            importing_oauth_configuration,
            credential,
            identity,
            status,
            feedback,
            selected_resource: None,
            time_zone,
            sender,
            receiver,
            generation: 1,
            sign_in_cancellation: None,
            refresh_cancellation: None,
            mutation_recovery_complete,
            mutation_recovery_in_progress: false,
            mutation_in_flight: false,
            refresh_after_mutation: false,
            pending_task_save_recovery: None,
            pending_task_completion_recovery: None,
            pending_task_delete_recovery: None,
            pending_completed_task_deletes_recovery: None,
            pending_task_ordering_recovery: None,
            pending_event_save_recovery: None,
            event_move_preview: None,
            pending_event_delete_recovery: None,
            pending_task_list_save_recovery: None,
            pending_task_list_delete_recovery: None,
        };
        if app.transport_session.is_some() {
            app.start_pending_recovery();
            if !startup_check {
                app.start_event_reminder_reconciliation();
                app.start_task_reminder_reconciliation(false);
            }
        }
        if !startup_check {
            app.refresh_automatic_notifications_or_cleanup();
        }
        app
    }

    /// Starts a read-only workspace with synthetic content and in-memory
    /// services. This constructor deliberately avoids loading UserDefaults,
    /// Keychain, diagnostics, caches, update helpers, and account transports.
    pub fn new_demo(creation_context: &eframe::CreationContext<'_>) -> Self {
        crate::ui_typography::install(&creation_context.egui_ctx);
        creation_context
            .egui_ctx
            .set_visuals_of(egui::Theme::Light, visuals_for_theme(egui::Theme::Light));
        creation_context
            .egui_ctx
            .set_visuals_of(egui::Theme::Dark, visuals_for_theme(egui::Theme::Dark));

        let time_zone = local_time_zone().unwrap_or(Tz::UTC);
        let now = Utc::now();
        let snapshot = demo_workspace_snapshot(now, time_zone);
        let snapshot_store = Arc::new(MemorySnapshotStore::new(Some(snapshot.clone())));
        let (sender, receiver) = mpsc::channel();
        let app_preferences = AppPreferences {
            appearance: AppearancePreference::Light,
            ..AppPreferences::default()
        };
        creation_context
            .egui_ctx
            .set_theme(appearance_theme_preference(app_preferences.appearance));

        let mut product_ui = ProductUiState::default();
        product_ui.set_demo_mode(true);
        product_ui.set_theme(creation_context.egui_ctx.theme());
        product_ui.restore_workspace_shortcuts(WorkspaceShortcutSettings::default());
        product_ui.restore_google_transport_settings(
            ProductTransport::GoogleRest,
            "",
            "Демо-режим: подключения Google отключены.",
        );
        product_ui.restore_updater_settings(
            false,
            false,
            false,
            format!("Версия {}", env!("CARGO_PKG_VERSION")),
            "Обновления отключены в демо-режиме.",
        );
        product_ui.restore_login_item_settings(
            false,
            false,
            "Системные службы отключены в демо-режиме.",
        );
        product_ui
            .restore_diagnostics_settings(false, "Локальная диагностика отключена в демо-режиме.");
        product_ui.restore_automatic_notification_preferences(
            false,
            "Уведомления отключены в демо-режиме.",
        );
        product_ui.restore_visible_calendar_ids(None, &snapshot);
        product_ui.restore_task_preferences(TaskWorkspacePreferences::default());
        product_ui.set_onboarding_status("Демо содержит только синтетические данные.");
        product_ui.set_sign_in_available(false);

        Self {
            demo_mode: true,
            startup_check_pending: false,
            product_ui,
            app_preferences,
            app_preferences_storage: Box::new(
                crate::ui_preferences::MemoryAppPreferencesStorage::default(),
            ),
            shortcut_preferences_storage: Box::new(
                DemoWorkspaceShortcutPreferencesStorage::default(),
            ),
            diagnostics_preferences_storage: Box::new(DemoDiagnosticsPreferencesStorage::default()),
            #[cfg(target_vendor = "apple")]
            native_updater: None,
            startup_preferences_storage: Box::new(DemoStartupPreferencesStorage {
                completed: true,
            }),
            google_transport_preferences: GoogleTransportPreferences::default(),
            google_transport_preferences_storage: Box::new(
                DemoGoogleTransportPreferencesStorage::default(),
            ),
            login_item_service: Box::new(DisabledLoginItemService),
            active_transport: GoogleTransportKind::Rest,
            transport_session: None,
            diagnostics: None,
            egui_context: creation_context.egui_ctx.clone(),
            snapshot,
            snapshot_store,
            snapshot_persistence_available: false,
            task_preferences: TaskWorkspacePreferences::default(),
            task_preferences_store: None,
            notification_preferences: NotificationPreferences {
                automatic_notifications_enabled: false,
            },
            notification_preferences_store: None,
            notification_center: Rc::new(
                crate::macos_notifications::MemoryNotificationCenter::default(),
            ),
            automatic_notification_generation: 0,
            automatic_notification_refresh_in_flight: false,
            automatic_notification_last_refresh: None,
            automatic_notification_cancellation: None,
            task_metadata_store: None,
            task_reminder_generation: 0,
            event_reminder_store: None,
            event_reminder_generation: 0,
            secrets: Arc::new(crate::google_credentials::MemorySecretStore::default()),
            http: Arc::new(DisabledDemoGoogleHttp),
            configuration: None,
            importing_oauth_configuration: false,
            credential: None,
            identity: None,
            status: WorkspaceUiStatus::Demo,
            feedback: None,
            selected_resource: None,
            time_zone,
            sender,
            receiver,
            generation: 1,
            sign_in_cancellation: None,
            refresh_cancellation: None,
            mutation_recovery_complete: true,
            mutation_recovery_in_progress: false,
            mutation_in_flight: false,
            refresh_after_mutation: false,
            pending_task_save_recovery: None,
            pending_task_completion_recovery: None,
            pending_task_delete_recovery: None,
            pending_completed_task_deletes_recovery: None,
            pending_task_ordering_recovery: None,
            pending_event_save_recovery: None,
            event_move_preview: None,
            pending_event_delete_recovery: None,
            pending_task_list_save_recovery: None,
            pending_task_list_delete_recovery: None,
        }
    }

    /// Configure only the synthetic workspace used for renderer screenshots.
    pub fn select_visual_demo(&mut self, options: crate::visual_demo::VisualDemoOptions) {
        use crate::shortcut_preferences::WorkspaceShortcutAction;
        use crate::task_policy::TaskWorkspacePresentation;
        use crate::visual_demo::VisualSurface;

        if !self.demo_mode || self.status != WorkspaceUiStatus::Demo {
            return;
        }
        self.snapshot = visual_demo_snapshot(Utc::now(), self.time_zone);
        self.product_ui
            .restore_visible_calendar_ids(None, &self.snapshot);
        self.app_preferences.appearance = if options.dark {
            AppearancePreference::Dark
        } else {
            AppearancePreference::Light
        };
        let action = match options.surface {
            VisualSurface::Tasks | VisualSurface::Columns | VisualSurface::TaskCreate => {
                WorkspaceShortcutAction::Tasks
            }
            _ => WorkspaceShortcutAction::Calendar,
        };
        let mut local_intents = Vec::new();
        let environment = self.environment();
        self.product_ui.dispatch_workspace_action(
            action,
            &self.snapshot,
            environment,
            self.status,
            &mut local_intents,
        );
        // This initialization only sets visual presentation. Do not send a
        // synthetic select intent into a transport or a persistence layer.
        self.product_ui.set_calendar_mode(match options.surface {
            VisualSurface::Day => CalendarPresentationMode::Day,
            VisualSurface::Month => CalendarPresentationMode::Month,
            _ => CalendarPresentationMode::Week,
        });
        self.product_ui
            .set_task_presentation(match options.surface {
                VisualSurface::Columns => TaskWorkspacePresentation::Columns,
                _ => TaskWorkspacePresentation::List,
            });
        self.product_ui.set_settings_open(matches!(
            options.surface,
            VisualSurface::Settings | VisualSurface::Support
        ));
        if options.surface == VisualSurface::Support {
            self.product_ui.open_visual_support();
        }
        if options.surface == VisualSurface::TaskCreate {
            self.product_ui.create_task(&self.snapshot);
        }
        if let Some((event, calendar)) = visual_demo_editor_fixture(&self.snapshot) {
            match options.surface {
                // Use ordinary drafts without leaving Demo mode or enabling I/O.
                VisualSurface::EventEditor => {
                    self.product_ui.edit_event(event, calendar, self.time_zone);
                }
                VisualSurface::EventCreate => {
                    if let Some(start) = event.end.instant {
                        // The fixture's empty Tuesday 13:30 slot uses the same
                        // one-hour prefill logic as a click in the week grid.
                        let start = start.with_timezone(&Utc) + ChronoDuration::minutes(150);
                        self.product_ui.prefill_visual_demo_event_from_slot(
                            &self.snapshot,
                            environment,
                            crate::product_ui::CalendarDraftSlot::Timed(start),
                        );
                    }
                }
                _ => {}
            }
        }
    }

    /// Read the existing REST login once for the current month and tasks.
    /// Keep the demo workspace's isolated stores and UI mutation guard.
    /// No normal account session, journal, updater or notification service is
    /// constructed, and no Keychain writes are attempted.
    pub fn new_account_preview(creation_context: &eframe::CreationContext<'_>) -> Self {
        let mut app = Self::new_demo(creation_context);
        app.product_ui.set_account_preview(true);
        app.product_ui.restore_google_transport_settings(
            ProductTransport::GoogleRest,
            "",
            "Сохранённый вход Google REST · только чтение",
        );
        app.snapshot = WorkspaceSnapshot::empty();
        app.product_ui
            .restore_visible_calendar_ids(None, &app.snapshot);
        let environment = app.environment();
        let Some(range) = CalendarDatePolicy::range_containing(
            environment.now,
            CalendarPresentationMode::Month,
            environment.time_zone,
            environment.first_weekday,
        ) else {
            app.status = WorkspaceUiStatus::Failed;
            app.feedback = Some("Не удалось определить диапазон календаря.".to_owned());
            return app;
        };
        let cancellation = Arc::new(OperationCancellation::new());
        app.refresh_cancellation = Some(Arc::clone(&cancellation));
        app.status = WorkspaceUiStatus::Loading;
        let generation = app.generation;
        let sender = app.sender.clone();
        let context = app.egui_context.clone();
        thread::spawn(move || {
            let result = read_account_preview(
                &ReadOnlyPreviewKeychain::new(true),
                Arc::new(AccountPreviewHttp(GoogleURLSessionHTTPClient::new())),
                &range,
                cancellation.as_ref(),
            );
            // CLI smoke-test observation only; never print identities, request
            // bodies, diagnostics, Google responses or any product content.
            let outcome = match &result {
                Ok(_) => "restored",
                Err(GoogleReadError::Runner(GoogleRunnerError::Token(
                    crate::google_runner::TokenFailure::SetupRequired,
                ))) => "saved-login-unavailable",
                Err(GoogleReadError::Runner(GoogleRunnerError::Token(
                    crate::google_runner::TokenFailure::Authentication,
                ))) => "authentication-unavailable",
                Err(_) => "read-failed",
            };
            eprintln!("g-calendar account preview: {outcome}");
            let _ = sender.send(BackgroundMessage::AccountPreviewRead { generation, result });
            context.request_repaint();
        });
        app
    }

    fn environment(&self) -> ProductUiEnvironment {
        let calendar_week_start = self.app_preferences.calendar_week_start;
        let system_first_weekday = if calendar_week_start == CalendarWeekStart::System {
            system_first_weekday()
        } else {
            2
        };
        ProductUiEnvironment {
            now: Utc::now(),
            time_zone: self.time_zone,
            first_weekday: calendar_week_start.first_weekday(system_first_weekday),
            appearance: self.app_preferences.appearance,
            calendar_week_start,
            external_services_enabled: !self.demo_mode,
            palette: self.product_ui.palette(),
        }
    }

    fn start_account_avatar_if_available(&self) {
        if self.demo_mode {
            return;
        }
        let Some((tag, request)) = self
            .transport_session
            .as_ref()
            .and_then(|session| session.executor.take_avatar_request())
        else {
            return;
        };
        let sender = self.sender.clone();
        let context = self.egui_context.clone();
        thread::spawn(move || {
            if let Some(avatar) = request.load()
                && sender
                    .send(BackgroundMessage::AccountAvatarReady { tag, avatar })
                    .is_ok()
            {
                context.request_repaint();
            }
        });
    }

    fn record_mutation_diagnostic(
        &self,
        operation: GoogleOperation,
        outcome: MutationDiagnosticOutcome,
    ) {
        let Some(logger) = &self.diagnostics else {
            return;
        };
        let observer = DiagnosticGoogleMutationObserver::new(Arc::clone(logger));
        observer.mutation_finished(operation, outcome, None);
    }

    fn process_background_messages(&mut self) {
        while let Ok(message) = self.receiver.try_recv() {
            match message {
                BackgroundMessage::SignIn {
                    generation,
                    configuration,
                    result,
                } if generation == self.generation => {
                    self.sign_in_cancellation = None;
                    match result {
                        Ok(credential) => {
                            let session = build_transport_session(
                                GoogleTransportKind::Rest,
                                &self.google_transport_preferences,
                                Some(&configuration),
                                Some(&credential),
                                Arc::clone(&self.http),
                                self.diagnostics.as_ref().map(Arc::clone),
                            );
                            let persisted = session
                                .map_err(|_| GoogleCredentialStoreError::Authentication)
                                .and_then(|session| {
                                    let session = session
                                        .ok_or(GoogleCredentialStoreError::Authentication)?;
                                    let saved = if self.importing_oauth_configuration {
                                        let bundled = bundled_configuration()
                                            .ok_or(GoogleCredentialStoreError::Authentication)?;
                                        GoogleAuthorizationPersistence::save_imported_same_client(
                                            &configuration,
                                            &bundled,
                                            &credential,
                                            self.secrets.as_ref(),
                                        )
                                    } else {
                                        ensure_configuration(&configuration, self.secrets.as_ref())
                                            .and_then(|()| {
                                                GoogleAuthorizationPersistence::save(
                                                    &configuration,
                                                    &credential,
                                                    None,
                                                    self.secrets.as_ref(),
                                                )
                                            })
                                    };
                                    saved.map(|()| session)
                                });
                            match persisted {
                                Ok(session) => {
                                    self.active_transport = GoogleTransportKind::Rest;
                                    self.identity = Some(session.mutation_namespace.clone());
                                    self.configuration = Some(configuration);
                                    self.importing_oauth_configuration = false;
                                    self.credential = Some(credential);
                                    self.transport_session = Some(session);
                                    self.product_ui.set_google_account_avatar(None);
                                    if !self.startup_preferences_storage.completed() {
                                        self.product_ui.set_startup_preferences_open(true);
                                    }
                                    self.product_ui.set_onboarding_status(
                                        "Аккаунт подключён. Загружаем данные…",
                                    );
                                    self.reload_profile_snapshot();
                                    self.start_event_reminder_reconciliation();
                                    self.start_task_reminder_reconciliation(false);
                                    self.status = WorkspaceUiStatus::Loading;
                                    self.start_pending_recovery();
                                }
                                Err(_) => {
                                    self.status = WorkspaceUiStatus::Failed;
                                    self.feedback = Some(
                                        "Не удалось безопасно сохранить подключение Google."
                                            .to_owned(),
                                    );
                                }
                            }
                        }
                        Err(GoogleDesktopLoginError::Cancelled) => {
                            self.status = WorkspaceUiStatus::SetupRequired;
                            self.product_ui
                                .set_onboarding_status("Вход отменён. Можно попробовать ещё раз.");
                        }
                        Err(_) => {
                            self.status = WorkspaceUiStatus::SetupRequired;
                            self.product_ui.set_onboarding_status(
                                "Не удалось подключиться к Google. Проверьте сеть и повторите вход.",
                            );
                        }
                    }
                }
                BackgroundMessage::AccountPreviewRead { generation, result }
                    if generation == self.generation && self.demo_mode =>
                {
                    self.refresh_cancellation = None;
                    match result {
                        Ok(snapshot) => {
                            self.snapshot = snapshot;
                            self.product_ui
                                .restore_visible_calendar_ids(None, &self.snapshot);
                            self.status = WorkspaceUiStatus::Ready;
                        }
                        Err(_) => {
                            self.status = WorkspaceUiStatus::Failed;
                            self.feedback = Some(
                                "Не удалось прочитать сохранённый REST-вход или загрузить данные Google. Основное приложение не изменено."
                                    .to_owned(),
                            );
                        }
                    }
                }
                BackgroundMessage::AccountAvatarReady { tag, avatar }
                    if !self.demo_mode
                        && self.transport_session.as_ref().is_some_and(|session| {
                            session.kind == GoogleTransportKind::Rest
                                && session.executor.owns_avatar_load(&tag)
                        }) =>
                {
                    let picture = egui::ColorImage::from_rgba_unmultiplied(
                        [AVATAR_SIDE, AVATAR_SIDE],
                        &avatar.rgba,
                    );
                    let texture = self.egui_context.load_texture(
                        "google-account-avatar",
                        picture,
                        egui::TextureOptions::LINEAR,
                    );
                    self.product_ui.set_google_account_avatar(Some(texture));
                }
                BackgroundMessage::Refresh {
                    generation,
                    result,
                    persistence_failed,
                } if generation == self.generation => {
                    self.refresh_cancellation = None;
                    let was_startup_check = std::mem::take(&mut self.startup_check_pending);
                    if was_startup_check {
                        let outcome = match (&result, persistence_failed) {
                            (Ok(_), false) => "ready",
                            (Ok(_), true) => "cache-unavailable",
                            (Err(_), _) => "read-failed",
                        };
                        eprintln!("g-calendar startup check: {outcome}");
                    }
                    match result {
                        Ok(snapshot) => {
                            self.snapshot = snapshot;
                            self.status = WorkspaceUiStatus::Ready;
                            if persistence_failed {
                                self.feedback = Some(
                                    "Данные загружены, но не удалось сохранить локальный снимок."
                                        .to_owned(),
                                );
                            }
                            self.sync_task_favorites(false);
                            self.start_task_reminder_reconciliation(true);
                            if !was_startup_check {
                                self.start_account_avatar_if_available();
                            }
                        }
                        Err(error) => {
                            self.status = if self.snapshot.fetched_at
                                != WorkspaceSnapshot::empty().fetched_at
                            {
                                WorkspaceUiStatus::Offline
                            } else {
                                WorkspaceUiStatus::Failed
                            };
                            self.feedback = Some(error.to_string());
                        }
                    }
                }
                BackgroundMessage::AutomaticAuthorization {
                    generation,
                    namespace,
                    result,
                } if self.automatic_notification_is_current(generation, &namespace, true) => {
                    match result {
                        Ok(status) if status.authorization.allows_scheduling() => {
                            self.product_ui.set_automatic_notification_status(
                                "Разрешение macOS получено; проверяем календарь…",
                            );
                            self.start_automatic_google_read(generation, namespace);
                        }
                        Ok(status) => {
                            self.automatic_notification_refresh_in_flight = false;
                            let message = match status.authorization {
                                NotificationAuthorization::Denied => {
                                    "Уведомления запрещены в настройках macOS."
                                }
                                NotificationAuthorization::NotDetermined => {
                                    "Включите уведомления, чтобы запросить разрешение macOS."
                                }
                                NotificationAuthorization::Unknown => {
                                    "Не удалось определить разрешение macOS."
                                }
                                _ => "Уведомления macOS недоступны.",
                            };
                            self.product_ui.set_automatic_notification_status(message);
                        }
                        Err(_) => {
                            self.automatic_notification_refresh_in_flight = false;
                            self.product_ui.set_automatic_notification_status(
                                "Не удалось проверить разрешение macOS.",
                            );
                        }
                    }
                }
                BackgroundMessage::SettingsNotificationStatus { result } => match result {
                    Ok(status) => self.product_ui.set_notification_runtime_status(status),
                    Err(_) => self.product_ui.set_notification_runtime_status_failed(),
                },
                BackgroundMessage::ExternalActionFinished { action, success } => match action {
                    ExternalAction::OpenSupport(provider) => {
                        self.product_ui.set_support_status(if success {
                            format!("Страница {} открыта в браузере.", provider.title())
                        } else {
                            format!(
                                "Не удалось открыть {}. Скопируйте ссылку и откройте её вручную.",
                                provider.title()
                            )
                        })
                    }
                    ExternalAction::CopySupportLink(_) => {
                        self.product_ui.set_support_status(if success {
                            "Ссылка скопирована."
                        } else {
                            "Не удалось скопировать ссылку. Откройте страницу вручную."
                        })
                    }
                },
                BackgroundMessage::DiagnosticsCleared { result } => {
                    self.product_ui.set_diagnostics_status(match result {
                        Ok(()) => "Логи очищены.",
                        Err(()) => "Не удалось очистить логи. Попробуйте ещё раз.",
                    });
                }
                BackgroundMessage::AutomaticPermission {
                    generation,
                    namespace,
                    result,
                } if self.automatic_notification_is_current(generation, &namespace, true) => {
                    match result {
                        Ok(true) => {
                            self.product_ui.set_automatic_notification_status(
                                "Разрешение получено; проверяем календарь…",
                            );
                            self.start_automatic_google_read(generation, namespace);
                        }
                        Ok(false) => {
                            self.automatic_notification_refresh_in_flight = false;
                            self.product_ui.set_automatic_notification_status(
                                "Уведомления запрещены в настройках macOS.",
                            );
                        }
                        Err(_) => {
                            self.automatic_notification_refresh_in_flight = false;
                            self.product_ui.set_automatic_notification_status(
                                "Не удалось запросить разрешение macOS.",
                            );
                        }
                    }
                }
                BackgroundMessage::AutomaticRead {
                    generation,
                    namespace,
                    result,
                } if self.automatic_notification_is_current(generation, &namespace, true) => {
                    self.automatic_notification_cancellation = None;
                    match result {
                        Ok(read) => {
                            let sender = self.sender.clone();
                            self.notification_center.pending(Box::new(move |result| {
                                let _ = sender.send(BackgroundMessage::AutomaticPending {
                                    generation,
                                    namespace,
                                    read,
                                    result,
                                });
                            }));
                        }
                        Err(_) => {
                            self.automatic_notification_refresh_in_flight = false;
                            self.product_ui.set_automatic_notification_status(
                                "Не удалось прочитать все данные календаря; расписание сохранено.",
                            );
                        }
                    }
                }
                BackgroundMessage::AutomaticPending {
                    generation,
                    namespace,
                    read,
                    result,
                } if self.automatic_notification_is_current(generation, &namespace, true) => {
                    match result {
                        Ok(requests) => {
                            let pending = requests
                                .iter()
                                .filter_map(from_notification_request)
                                .filter(|request| request.namespace == namespace)
                                .collect::<Vec<_>>();
                            let now = Utc::now();
                            let plan = plan_read(&read, &namespace, now, self.time_zone);
                            let reconciliation =
                                reconcile_pending(&read, &plan, &pending, &namespace, now);
                            self.schedule_automatic_upserts(generation, namespace, reconciliation);
                        }
                        Err(_) => {
                            self.automatic_notification_refresh_in_flight = false;
                            self.product_ui.set_automatic_notification_status(
                                "Не удалось прочитать macOS уведомления; расписание сохранено.",
                            );
                        }
                    }
                }
                BackgroundMessage::AutomaticUpserts {
                    generation,
                    namespace,
                    reconciliation,
                    result,
                } => {
                    if self.automatic_notification_is_current(generation, &namespace, true) {
                        if result.is_err() {
                            self.automatic_notification_refresh_in_flight = false;
                            self.product_ui.set_automatic_notification_status(
                                "Не удалось записать новые уведомления; прежнее расписание сохранено.",
                            );
                        } else if reconciliation.remove_identifiers.is_empty() {
                            self.finish_automatic_refresh(&reconciliation);
                        } else {
                            let sender = self.sender.clone();
                            self.notification_center.cancel_pending(
                                reconciliation.remove_identifiers,
                                Box::new(move |result| {
                                    let _ = sender.send(BackgroundMessage::AutomaticPruned {
                                        generation,
                                        namespace,
                                        result,
                                    });
                                }),
                            );
                        }
                    } else if !self
                        .notification_preferences
                        .automatic_notifications_enabled
                        && self.active_notification_namespace() == namespace
                    {
                        let cleanup_generation = self.automatic_notification_generation;
                        self.start_automatic_profile_cleanup(cleanup_generation, namespace);
                    }
                }
                BackgroundMessage::AutomaticPruned {
                    generation,
                    namespace,
                    result,
                } if self.automatic_notification_is_current(generation, &namespace, true) => {
                    self.automatic_notification_refresh_in_flight = false;
                    self.product_ui
                        .set_automatic_notification_status(if result.is_ok() {
                            "Автоматические уведомления обновлены."
                        } else {
                            "Не удалось удалить устаревшие уведомления."
                        });
                }
                BackgroundMessage::AutomaticCleanupCandidates {
                    generation,
                    namespace,
                    result,
                } if self.automatic_notification_is_current(generation, &namespace, false) => {
                    match result {
                        Ok(summaries) => {
                            let identifiers = summaries
                                .into_iter()
                                .filter(|summary| {
                                    summary
                                        .identifier
                                        .starts_with(AUTOMATIC_NOTIFICATION_PREFIX)
                                        && summary.workspace_context.as_deref()
                                            == Some(namespace.as_str())
                                })
                                .map(|summary| summary.identifier)
                                .collect::<Vec<_>>();
                            if identifiers.is_empty() {
                                self.automatic_notification_refresh_in_flight = false;
                                self.product_ui.set_automatic_notification_status(
                                    "Автоматические уведомления выключены.",
                                );
                            } else {
                                let sender = self.sender.clone();
                                self.notification_center.cancel_pending(
                                    identifiers,
                                    Box::new(move |result| {
                                        let _ = sender.send(
                                            BackgroundMessage::AutomaticCleanupComplete {
                                                generation,
                                                namespace,
                                                result,
                                            },
                                        );
                                    }),
                                );
                            }
                        }
                        Err(_) => {
                            self.automatic_notification_refresh_in_flight = false;
                            self.product_ui.set_automatic_notification_status(
                                "Не удалось отменить уведомления этого профиля.",
                            );
                        }
                    }
                }
                BackgroundMessage::AutomaticCleanupComplete {
                    generation,
                    namespace,
                    result,
                } if self.automatic_notification_is_current(generation, &namespace, false) => {
                    self.automatic_notification_refresh_in_flight = false;
                    self.product_ui
                        .set_automatic_notification_status(if result.is_ok() {
                            "Автоматические уведомления выключены."
                        } else {
                            "Не удалось отменить уведомления этого профиля."
                        });
                }
                BackgroundMessage::TaskReminderExactRead {
                    generation,
                    namespace,
                    expectation,
                    local_reminder_at,
                    result,
                } if self.task_reminder_is_current(generation, &namespace) => {
                    self.mutation_in_flight = false;
                    match result {
                        Ok(task) if task_matches_save_expectation(&task, &expectation) => {
                            let persisted =
                                self.apply_task_reminder_choice(&task, local_reminder_at);
                            self.product_ui.task_save_finished(persisted);
                            if !persisted {
                                self.feedback = Some(
                                    "Не удалось сохранить локальное напоминание задачи.".to_owned(),
                                );
                            }
                        }
                        Ok(_) => {
                            self.product_ui.task_save_finished(false);
                            self.feedback = Some(
                            "Задача изменилась в Google; обновите данные перед сохранением локального напоминания."
                                .to_owned(),
                        );
                        }
                        Err(_) => {
                            self.product_ui.task_save_finished(false);
                            self.feedback = Some(
                            "Не удалось точно прочитать задачу; локальное напоминание не изменено."
                                .to_owned(),
                        );
                        }
                    }
                }
                BackgroundMessage::TaskReminderStatus {
                    generation,
                    namespace,
                    task,
                    request,
                    permission_request_attempted,
                    allow_permission_request,
                    result,
                } if self.task_reminder_is_current(generation, &namespace) => match result {
                    Ok(status) if status.authorization.allows_scheduling() => {
                        self.cancel_task_pending_then_schedule(
                            generation, namespace, *task, request,
                        );
                    }
                    Ok(status)
                        if status.authorization == NotificationAuthorization::NotDetermined
                            && allow_permission_request
                            && !permission_request_attempted =>
                    {
                        let sender = self.sender.clone();
                        self.notification_center
                            .request_permission(Box::new(move |_result| {
                                let _ = sender.send(BackgroundMessage::TaskReminderPermission {
                                    generation,
                                    namespace,
                                    task,
                                    request,
                                });
                            }));
                    }
                    Ok(status) => {
                        let feedback = match status.authorization {
                            NotificationAuthorization::Denied => {
                                "Напоминание сохранено локально; разрешите уведомления в настройках macOS."
                            }
                            NotificationAuthorization::NotDetermined => {
                                "Напоминание сохранено локально; macOS не выдала разрешение."
                            }
                            NotificationAuthorization::Unknown => {
                                "Напоминание сохранено локально; статус разрешения macOS неизвестен."
                            }
                            _ => "Напоминание сохранено локально, но уведомления недоступны.",
                        };
                        self.cancel_task_reminder(
                            generation,
                            namespace,
                            task.id.clone(),
                            false,
                            Some(feedback),
                        );
                    }
                    Err(_) => self.cancel_task_reminder(
                        generation,
                        namespace,
                        task.id.clone(),
                        false,
                        Some(
                            "Напоминание сохранено локально, но статус macOS не удалось проверить.",
                        ),
                    ),
                },
                BackgroundMessage::TaskReminderPermission {
                    generation,
                    namespace,
                    task,
                    request,
                } if self.task_reminder_is_current(generation, &namespace) => {
                    let sender = self.sender.clone();
                    self.notification_center.status(Box::new(move |result| {
                        let _ = sender.send(BackgroundMessage::TaskReminderStatus {
                            generation,
                            namespace,
                            task,
                            request,
                            permission_request_attempted: true,
                            allow_permission_request: false,
                            result,
                        });
                    }));
                }
                BackgroundMessage::TaskReminderOperation {
                    generation,
                    namespace,
                    task_id,
                    operation,
                    result,
                } if self.task_reminder_is_current(generation, &namespace) => match operation {
                    TaskReminderOperationKind::CancelBeforeSchedule { request } => {
                        let _cancel_result = result;
                        let sender = self.sender.clone();
                        self.notification_center.schedule(
                            request,
                            Box::new(move |result| {
                                let _ = sender.send(BackgroundMessage::TaskReminderOperation {
                                    generation,
                                    namespace,
                                    task_id,
                                    operation: TaskReminderOperationKind::Schedule,
                                    result,
                                });
                            }),
                        );
                    }
                    TaskReminderOperationKind::Schedule => {
                        self.feedback = Some(if result.is_ok() {
                            "Локальное напоминание задачи сохранено.".to_owned()
                        } else {
                            "Напоминание сохранено локально, но не удалось запланировать уведомление macOS.".to_owned()
                        });
                    }
                    TaskReminderOperationKind::Cancel {
                        remove_metadata,
                        feedback,
                    } => {
                        if result.is_ok() {
                            if remove_metadata
                                && let Some(store) = self.task_metadata_store.as_ref()
                                && let Ok(identity) =
                                    LocalTaskMetadataIdentity::new(namespace.clone(), task_id)
                                && store.remove(&identity).is_err()
                            {
                                self.feedback = Some(
                                    "Уведомление отменено, но локальные настройки задачи не удалось удалить."
                                        .to_owned(),
                                );
                                continue;
                            }
                            if let Some(feedback) = feedback {
                                self.feedback = Some(feedback.to_owned());
                            }
                        } else {
                            self.feedback = Some(
                                "Не удалось отменить локальное уведомление задачи.".to_owned(),
                            );
                        }
                    }
                    TaskReminderOperationKind::FinishMoveMigration { migration } => {
                        if result.is_ok() {
                            if self.task_metadata_store.as_ref().is_none_or(|store| {
                                store.finish_verified_migration(&migration).is_err()
                            }) {
                                self.feedback = Some(
                                    "Уведомление отменено, но локальные настройки переноса не удалось завершить."
                                        .to_owned(),
                                );
                            }
                        } else {
                            self.feedback = Some(
                                "Не удалось отменить старое уведомление после переноса задачи."
                                    .to_owned(),
                            );
                        }
                    }
                },
                BackgroundMessage::TaskReminderReconcileStatus {
                    generation,
                    namespace,
                    tasks,
                    result: Ok(status),
                } if self.task_reminder_is_current(generation, &namespace) => {
                    self.start_task_reminder_exact_reads(
                        generation,
                        namespace,
                        tasks,
                        status.authorization,
                    );
                }
                BackgroundMessage::TaskReminderReconcileStatus {
                    generation,
                    namespace,
                    result: Err(_),
                    ..
                } if self.task_reminder_is_current(generation, &namespace) => {
                    self.feedback = Some(
                        "Не удалось проверить разрешение macOS для напоминаний задач.".to_owned(),
                    );
                }
                BackgroundMessage::TaskReminderReconcileRead {
                    generation,
                    namespace,
                    authorization,
                    observations,
                } if self.task_reminder_is_current(generation, &namespace) => {
                    for (expected_identity, observation) in observations {
                        let TaskReminderObservation::Present(task) = observation else {
                            continue;
                        };
                        if task.selection_identity() != expected_identity {
                            continue;
                        }
                        let identity = match LocalTaskMetadataIdentity::new(
                            namespace.clone(),
                            task.id.clone(),
                        ) {
                            Ok(identity) => identity,
                            Err(_) => continue,
                        };
                        let Some(store) = self.task_metadata_store.as_ref() else {
                            continue;
                        };
                        let Ok(metadata) = store.metadata(&identity) else {
                            continue;
                        };
                        let Some(fire_date) = metadata.reminder_at else {
                            continue;
                        };
                        if task.completed
                            || task.deleted
                            || fire_date <= Utc::now()
                            || !authorization.allows_scheduling()
                        {
                            self.cancel_task_reminder(
                                generation,
                                namespace.clone(),
                                task.id.clone(),
                                false,
                                None,
                            );
                        } else if let Ok(request) = task_reminder_request_for_transport(
                            &namespace,
                            &task,
                            fire_date,
                            self.active_transport,
                        ) {
                            self.request_task_reminder_schedule(
                                generation,
                                namespace.clone(),
                                *task,
                                request,
                                false,
                                true,
                            );
                        }
                    }
                }
                BackgroundMessage::EventReminderStatus {
                    generation,
                    namespace,
                    identity,
                    request,
                    permission_request_attempted,
                    result,
                } if self.event_reminder_is_current(generation, &namespace) => match result {
                    Ok(status) if status.authorization.allows_scheduling() => {
                        self.cancel_event_pending_then_schedule(generation, namespace, request);
                    }
                    Ok(status)
                        if status.authorization == NotificationAuthorization::NotDetermined
                            && !permission_request_attempted =>
                    {
                        let sender = self.sender.clone();
                        self.notification_center
                            .request_permission(Box::new(move |result| {
                                let _ = sender.send(BackgroundMessage::EventReminderPermission {
                                    generation,
                                    namespace,
                                    identity,
                                    request,
                                    result,
                                });
                            }));
                    }
                    Ok(status) => {
                        let message = match status.authorization {
                            NotificationAuthorization::Denied => {
                                "Напоминание сохранено локально; разрешите уведомления в настройках macOS."
                            }
                            NotificationAuthorization::NotDetermined => {
                                "Напоминание сохранено локально; macOS не выдала разрешение."
                            }
                            NotificationAuthorization::Unknown => {
                                "Напоминание сохранено локально; статус разрешения macOS неизвестен."
                            }
                            _ => "Напоминание сохранено локально, но уведомления недоступны.",
                        };
                        self.cancel_event_reminder(
                            generation,
                            namespace,
                            identity,
                            false,
                            None,
                            Some(message),
                        );
                    }
                    Err(_) => {
                        self.cancel_event_reminder(
                                generation,
                                namespace,
                                identity,
                                false,
                                None,
                                Some("Напоминание сохранено локально, но статус macOS не удалось проверить."),
                            );
                    }
                },
                BackgroundMessage::EventReminderPermission {
                    generation,
                    namespace,
                    identity,
                    request,
                    result,
                } if self.event_reminder_is_current(generation, &namespace) => {
                    let _request_result = result;
                    let sender = self.sender.clone();
                    self.notification_center.status(Box::new(move |result| {
                        let _ = sender.send(BackgroundMessage::EventReminderStatus {
                            generation,
                            namespace,
                            identity,
                            request,
                            permission_request_attempted: true,
                            result,
                        });
                    }));
                }
                BackgroundMessage::EventReminderReconcileStatus {
                    generation,
                    namespace,
                    result: Ok(status),
                } if self.event_reminder_is_current(generation, &namespace) => {
                    self.start_event_reminder_exact_reads(
                        generation,
                        namespace,
                        status.authorization,
                    );
                }
                BackgroundMessage::EventReminderReconcileRead {
                    generation,
                    namespace,
                    authorization,
                    read,
                } if self.event_reminder_is_current(generation, &namespace) => {
                    let Some(store) = self.event_reminder_store.as_ref() else {
                        return;
                    };
                    let Ok(records) = store.all() else {
                        self.feedback =
                            Some("Не удалось прочитать локальные напоминания событий.".to_owned());
                        continue;
                    };
                    let actions = match plan_event_reminder_reconciliation(
                        &records,
                        &read,
                        authorization,
                        &namespace,
                        Utc::now(),
                    ) {
                        Ok(actions) => actions,
                        Err(_) => {
                            self.feedback = Some(
                                "Не удалось проверить локальные напоминания событий.".to_owned(),
                            );
                            continue;
                        }
                    };
                    self.execute_event_reminder_actions(generation, namespace, actions);
                }
                BackgroundMessage::EventReminderExactRead {
                    generation,
                    namespace,
                    expectation,
                    local_reminder_at,
                    result,
                } if self.event_reminder_is_current(generation, &namespace) => match result {
                    Ok(event) if event_matches_save_expectation(&event, &expectation) => {
                        let persisted = self.apply_event_reminder_choice(&event, local_reminder_at);
                        self.product_ui.event_save_finished(persisted);
                        if !persisted {
                            self.feedback = Some("Изменения события не записаны: локальное напоминание не удалось сохранить.".to_owned());
                        }
                    }
                    Ok(_) => {
                        self.product_ui.event_save_finished(false);
                        self.feedback = Some("Событие изменилось в Google; обновите данные перед сохранением локального напоминания.".to_owned());
                    }
                    Err(_) => {
                        self.product_ui.event_save_finished(false);
                        self.feedback = Some("Не удалось точно прочитать событие; локальное напоминание не изменено.".to_owned());
                    }
                },
                BackgroundMessage::EventReminderOperation {
                    generation,
                    namespace,
                    operation,
                    result,
                } if self.event_reminder_is_current(generation, &namespace) => match operation {
                    EventReminderOperation::CancelBeforeSchedule { request } => {
                        let _cancel_result = result;
                        let sender = self.sender.clone();
                        self.notification_center.schedule(
                            request,
                            Box::new(move |result| {
                                let _ = sender.send(BackgroundMessage::EventReminderOperation {
                                    generation,
                                    namespace,
                                    operation: EventReminderOperation::Schedule,
                                    result,
                                });
                            }),
                        );
                    }
                    EventReminderOperation::Schedule => {
                        self.feedback = Some(if result.is_ok() {
                            "Локальное напоминание события сохранено.".to_owned()
                        } else {
                            "Напоминание сохранено локально, но не удалось запланировать уведомление macOS.".to_owned()
                        });
                    }
                    EventReminderOperation::Cancel {
                        identity,
                        remove_metadata,
                        restore_on_failure,
                        feedback,
                    } => {
                        if result.is_ok() {
                            if remove_metadata
                                && let Some(store) = self.event_reminder_store.as_ref()
                                && store.set(None, &identity).is_err()
                            {
                                self.feedback = Some("Уведомление отменено, но локальные настройки события не удалось удалить.".to_owned());
                                continue;
                            }
                            if let Some(feedback) = feedback {
                                self.feedback = Some(feedback.to_owned());
                            }
                        } else {
                            if let Some(record) = restore_on_failure
                                && let Some(store) = self.event_reminder_store.as_ref()
                            {
                                let _ = store.set(Some(record), &identity);
                            }
                            self.feedback = Some(
                                "Не удалось отменить локальное уведомление события.".to_owned(),
                            );
                        }
                    }
                },
                BackgroundMessage::MutationRecovery {
                    generation,
                    operation,
                    result,
                    recovered_move,
                } if generation == self.generation => {
                    if let Some(operation) = operation {
                        let diagnostic_outcome = match &result {
                            Ok(Some(result)) => {
                                Some(MutationDiagnosticOutcome::from_result(&Ok(result.clone())))
                            }
                            Ok(None) => None,
                            Err(error) => Some(MutationDiagnosticOutcome::from_error(error)),
                        };
                        if let Some(outcome) = diagnostic_outcome {
                            self.record_mutation_diagnostic(operation, outcome);
                        }
                    }
                    self.mutation_recovery_in_progress = false;
                    match result {
                        Ok(recovered) => {
                            self.mutation_recovery_complete = true;
                            let recovering_event_move = self.event_move_preview.is_some();
                            if let Some(preview) = self.event_move_preview.take() {
                                let verified = if operation == Some(GoogleOperation::EventPatch) {
                                    recovered.as_ref().and_then(|result| {
                                        apply_user_mutation_result(
                                            MutationAction::EventMove,
                                            result,
                                            &MutationExpectation::EventMove(preview.expected),
                                            &self.snapshot,
                                        )
                                    })
                                } else {
                                    None
                                };
                                if let Some(snapshot) = verified {
                                    let persistence_failed = !self.snapshot_persistence_available
                                        || self.snapshot_store.commit(&snapshot).is_err();
                                    self.snapshot = snapshot;
                                    self.feedback = persistence_failed.then(|| {
                                        "Перенос подтверждён в Google, но локальный снимок не удалось сохранить.".to_owned()
                                    });
                                } else {
                                    self.feedback = Some(
                                        "Точное время переноса не подтверждено. Показываем последнее подтверждённое расписание и обновляем календарь.".to_owned(),
                                    );
                                }
                            }
                            if self.product_ui.calendar_creation_is_verifying()
                                && matches!(
                                    (operation, recovered.as_ref()),
                                    (
                                        Some(GoogleOperation::CalendarInsert),
                                        Some(GoogleMutationResult::CalendarVerified(_))
                                    )
                                )
                            {
                                self.product_ui.calendar_creation_verified();
                            }
                            let mut completed_deletes_recovered = false;
                            if let Some(expected) = self.pending_task_save_recovery.take() {
                                let recovered_task =
                                    recovered.as_ref().and_then(|result| match result {
                                        GoogleMutationResult::TaskVerified(task)
                                            if task_matches_save_expectation(task, &expected) =>
                                        {
                                            Some(task.clone())
                                        }
                                        _ => None,
                                    });
                                let task_was_created = recovered_task.is_some();
                                let reminder_persisted = recovered_task.is_none_or(|task| {
                                    self.apply_task_reminder_choice(
                                        &task,
                                        expected.local_reminder_at,
                                    )
                                });
                                self.product_ui.task_save_finished(task_was_created);
                                if task_was_created && !reminder_persisted {
                                    self.feedback = Some(
                                        "Задача сохранена, но локальное напоминание не удалось сохранить."
                                            .to_owned(),
                                    );
                                }
                            }
                            if let Some(expected) = self.pending_task_completion_recovery.take()
                                && expected.completed
                                && recovered.as_ref().is_some_and(|result| {
                                    matches!(
                                        result,
                                        GoogleMutationResult::TaskVerified(task)
                                            if task.selection_identity() == expected.identity
                                                && task.completed
                                                && !task.deleted
                                    )
                                })
                            {
                                self.cancel_task_reminder_after_verified_change(
                                    expected.identity.task_id,
                                    false,
                                    None,
                                );
                            }
                            if let Some(identity) = self.pending_task_delete_recovery.take() {
                                let task_was_deleted = operation
                                    == Some(GoogleOperation::TaskDelete)
                                    && recovered.as_ref().is_some_and(|result| {
                                        matches!(result, GoogleMutationResult::ResourceDeleted)
                                    });
                                if task_was_deleted {
                                    let snapshot = snapshot_reducer::apply(
                                        &VerifiedMutation::TaskDelete(identity.clone()),
                                        &self.snapshot,
                                    );
                                    let persistence_failed = !self.snapshot_persistence_available
                                        || self.snapshot_store.commit(&snapshot).is_err();
                                    self.snapshot = snapshot;
                                    if !self
                                        .snapshot
                                        .tasks
                                        .iter()
                                        .any(|task| !task.deleted && task.id == identity.task_id)
                                    {
                                        self.cancel_task_reminder_after_verified_change(
                                            identity.task_id,
                                            true,
                                            None,
                                        );
                                    }
                                    if persistence_failed {
                                        self.feedback = Some(
                                            "Удаление подтверждено в Google, но локальный снимок не сохранится надёжно."
                                                .to_owned(),
                                        );
                                    }
                                }
                                self.product_ui.task_delete_finished(task_was_deleted);
                            }
                            let recovered_completed_deletes =
                                recovered.as_ref().and_then(|result| match result {
                                    GoogleMutationResult::CompletedTasksDeleted(identities)
                                        if operation == Some(GoogleOperation::TaskDelete) =>
                                    {
                                        Some(identities.clone())
                                    }
                                    _ => None,
                                });
                            if let Some(expected) =
                                self.pending_completed_task_deletes_recovery.as_ref()
                            {
                                if recovered_completed_deletes
                                    .as_ref()
                                    .is_some_and(|verified| {
                                        same_task_identity_set(expected, verified)
                                    })
                                {
                                    let verified = recovered_completed_deletes.as_ref().unwrap();
                                    let persistence_failed =
                                        self.install_verified_completed_task_deletes(verified);
                                    self.pending_completed_task_deletes_recovery = None;
                                    completed_deletes_recovered = true;
                                    self.product_ui.completed_task_delete_finished();
                                    self.feedback = Some(if persistence_failed {
                                        "Выполненные задачи удалены в Google, но локальный снимок не сохранится надёжно.".to_owned()
                                    } else {
                                        format!(
                                            "Сверка подтвердила удаление выполненных задач: {}.",
                                            verified.len()
                                        )
                                    });
                                } else {
                                    self.mutation_recovery_complete = false;
                                    self.feedback = Some(
                                        "Сверка пакетного удаления не подтвердила весь ожидаемый набор; локальные данные сохранены.".to_owned(),
                                    );
                                }
                            } else if let Some(verified) = recovered_completed_deletes.as_ref() {
                                let persistence_failed =
                                    self.install_verified_completed_task_deletes(verified);
                                completed_deletes_recovered = true;
                                self.product_ui.completed_task_delete_finished();
                                self.feedback = Some(if persistence_failed {
                                    "Выполненные задачи удалены в Google, но локальный снимок не сохранится надёжно.".to_owned()
                                } else {
                                    format!(
                                        "Сверка подтвердила удаление выполненных задач: {}.",
                                        verified.len()
                                    )
                                });
                            }
                            if let Some(expected) = self.pending_event_save_recovery.take() {
                                let saved_event =
                                    recovered.as_ref().and_then(|result| match result {
                                        GoogleMutationResult::EventVerified(event)
                                            if event_matches_save_expectation(event, &expected) =>
                                        {
                                            Some(event.clone())
                                        }
                                        _ => None,
                                    });
                                let event_was_saved = saved_event.is_some();
                                let reminder_saved = saved_event.is_none_or(|event| {
                                    self.apply_event_reminder_choice(
                                        &event,
                                        expected.local_reminder_at,
                                    )
                                });
                                self.product_ui
                                    .event_save_finished(event_was_saved && reminder_saved);
                            }
                            if let Some(identity) = self.pending_event_delete_recovery.take() {
                                let event_was_deleted = recovered.as_ref().is_some_and(|result| {
                                    matches!(result, GoogleMutationResult::ResourceDeleted)
                                });
                                if event_was_deleted {
                                    self.cancel_deleted_event_reminder(identity.clone());
                                    let snapshot = snapshot_reducer::apply(
                                        &VerifiedMutation::EventDelete(identity),
                                        &self.snapshot,
                                    );
                                    let persistence_failed = !self.snapshot_persistence_available
                                        || self.snapshot_store.commit(&snapshot).is_err();
                                    self.snapshot = snapshot;
                                    if persistence_failed {
                                        self.feedback = Some(
                                            "Удаление подтверждено в Google, но локальный снимок не сохранится надёжно."
                                                .to_owned(),
                                        );
                                    }
                                }
                                self.product_ui.event_delete_finished(event_was_deleted);
                            }
                            if let Some(expected) = self.pending_task_list_save_recovery.take() {
                                let saved_list = recovered.as_ref().and_then(|result| {
                                    task_list_save_recovery_result(&expected, result)
                                });
                                self.product_ui
                                    .task_list_save_finished(saved_list.is_some(), saved_list);
                            }
                            if let Some(identity) = self.pending_task_list_delete_recovery.take() {
                                let deleted_identity = recovered.as_ref().and_then(|result| {
                                    task_list_delete_recovery_result(&identity, result)
                                });
                                let deleted = deleted_identity.is_some();
                                if let Some(deleted_identity) = deleted_identity {
                                    let snapshot = snapshot_reducer::apply(
                                        &VerifiedMutation::TaskListDelete(deleted_identity),
                                        &self.snapshot,
                                    );
                                    let persistence_failed = !self.snapshot_persistence_available
                                        || self.snapshot_store.commit(&snapshot).is_err();
                                    self.snapshot = snapshot;
                                    if persistence_failed {
                                        self.feedback = Some(
                                            "Удаление списка подтверждено в Google, но локальный снимок не сохранится надёжно."
                                                .to_owned(),
                                        );
                                    }
                                }
                                self.product_ui.task_list_delete_finished(deleted);
                            }
                            let has_ordering_recovery = self
                                .pending_task_ordering_recovery
                                .is_some()
                                || matches!(
                                    operation,
                                    Some(GoogleOperation::TaskMove | GoogleOperation::TaskReorder)
                                );
                            let ordering_recovery = recover_task_ordering_result(
                                operation,
                                self.pending_task_ordering_recovery.take().or_else(|| {
                                    recovered_move.as_deref().and_then(|move_context| {
                                        task_move_expectation_from_verified_context(
                                            move_context,
                                            &self.snapshot,
                                        )
                                        .map(|expected| {
                                            (
                                                MutationAction::TaskMove,
                                                MutationExpectation::TaskMove(expected),
                                            )
                                        })
                                    })
                                }),
                                recovered.as_ref(),
                                &self.snapshot,
                            );
                            if let Some(ordering_recovery) = ordering_recovery {
                                let metadata_migration_failed =
                                    ordering_recovery.move_source.as_ref().is_some_and(|source| {
                                        matches!(
                                            recovered.as_ref(),
                                            Some(GoogleMutationResult::TaskVerified(task))
                                                if prepare_verified_task_move_metadata(
                                                    self.identity.as_deref(),
                                                    self.task_metadata_store.as_ref().map(
                                                        |store| store.as_ref() as &dyn LocalTaskMetadataStoring,
                                                    ),
                                                    source,
                                                    task,
                                                )
                                                .is_err()
                                        )
                                    });
                                let persistence_failed = !self.snapshot_persistence_available
                                    || self
                                        .snapshot_store
                                        .commit(&ordering_recovery.snapshot)
                                        .is_err();
                                self.snapshot = ordering_recovery.snapshot;
                                if ordering_recovery.move_source.is_some() {
                                    self.sync_task_favorites(false);
                                }
                                if metadata_migration_failed {
                                    self.feedback = Some(
                                        "Задача перенесена, но локальные напоминание и избранное не удалось подготовить для нового списка.".to_owned(),
                                    );
                                } else if persistence_failed {
                                    self.feedback = Some(
                                        "Изменение подтверждено в Google, но локальный снимок не сохранится надёжно."
                                            .to_owned(),
                                    );
                                }
                                if !metadata_migration_failed
                                    && let (
                                        Some(source),
                                        Some(GoogleMutationResult::TaskVerified(destination)),
                                    ) = (ordering_recovery.move_source, recovered.as_ref())
                                    && source.task_id != destination.id
                                {
                                    self.finish_task_move_reminder_migration(&source, destination);
                                }
                            } else if has_ordering_recovery && recovered.is_some() {
                                self.feedback = Some(
                                    "Google подтвердил перестановку или перенос, но локальный результат нельзя безопасно сопоставить; список будет обновлён.".to_owned(),
                                );
                            }
                            if !recovering_event_move
                                && !has_ordering_recovery
                                && !completed_deletes_recovered
                                && self.pending_completed_task_deletes_recovery.is_none()
                                && let Some(recovered) = recovered
                                && let Some(snapshot) =
                                    apply_verified_result(&recovered, &self.snapshot)
                            {
                                let persistence_failed = !self.snapshot_persistence_available
                                    || self.snapshot_store.commit(&snapshot).is_err();
                                self.snapshot = snapshot;
                                if persistence_failed {
                                    self.feedback = Some(
                                        "Изменение Google подтверждено, но снимок не удалось сохранить локально."
                                            .to_owned(),
                                    );
                                }
                            }
                            self.start_refresh();
                        }
                        Err(_) => {
                            self.mutation_recovery_complete = false;
                            self.status = WorkspaceUiStatus::VerificationRequired;
                            self.feedback = Some(
                                "Не удалось проверить предыдущее изменение в Google. Новые записи временно отключены. Нажмите «Обновить», чтобы повторить проверку."
                                    .to_owned(),
                            );
                        }
                    }
                }
                BackgroundMessage::CompletedTaskDeletion {
                    generation,
                    requested,
                    initial_skipped,
                    result,
                } if generation == self.generation => {
                    let diagnostic_outcome = match &result {
                        Ok(outcome) => {
                            let outcome =
                                MutationDiagnosticOutcome::from_completed_task_deletion(outcome);
                            if initial_skipped > 0 && outcome == MutationDiagnosticOutcome::Verified
                            {
                                MutationDiagnosticOutcome::Failure
                            } else {
                                outcome
                            }
                        }
                        Err(error) => MutationDiagnosticOutcome::from_error(error),
                    };
                    self.record_mutation_diagnostic(
                        GoogleOperation::TaskDelete,
                        diagnostic_outcome,
                    );
                    self.mutation_in_flight = false;
                    self.product_ui.completed_task_delete_finished();
                    match result {
                        Ok(mut outcome) => {
                            outcome.skipped += initial_skipped;
                            let requested = requested.into_iter().collect::<HashSet<_>>();
                            if outcome
                                .verified
                                .iter()
                                .chain(&outcome.unresolved)
                                .any(|identity| !requested.contains(identity))
                            {
                                self.feedback = Some(
                                    "Удаления подтверждены, но их нельзя сопоставить с выбранными задачами; обновите список и выполните сверку.".to_owned(),
                                );
                                self.mutation_recovery_complete = false;
                                self.start_pending_recovery();
                                continue;
                            }

                            let persistence_failed =
                                self.install_verified_completed_task_deletes(&outcome.verified);
                            self.status = WorkspaceUiStatus::Ready;
                            let mut message =
                                format!("Удалено выполненных задач: {}.", outcome.verified.len());
                            if outcome.skipped > 0 {
                                message.push_str(&format!(" Пропущено: {}.", outcome.skipped));
                            }
                            if persistence_failed {
                                message.push_str(
                                    " Google подтвердил удаление, но локальный снимок не сохранится надёжно.",
                                );
                            }
                            if let Some(error) = &outcome.failure {
                                message.push_str(&format!(" Удаление остановлено: {error}."));
                            }
                            self.feedback = Some(message);

                            if !outcome.unresolved.is_empty() {
                                self.pending_completed_task_deletes_recovery =
                                    Some(outcome.unresolved);
                                self.mutation_recovery_complete = false;
                                self.start_pending_recovery();
                            } else {
                                self.start_refresh();
                            }
                        }
                        Err(error) => {
                            self.status = WorkspaceUiStatus::Ready;
                            self.feedback =
                                Some(format!("Не удалось удалить выполненные задачи: {error}."));
                            if matches!(error, GoogleMutationError::PendingVerification) {
                                self.mutation_recovery_complete = false;
                                self.start_pending_recovery();
                            }
                        }
                    }
                }
                BackgroundMessage::Mutation(message) if message.generation == self.generation => {
                    let MutationMessage {
                        action,
                        expectation,
                        result,
                        ..
                    } = *message;
                    self.record_mutation_diagnostic(
                        action.google_operation(),
                        MutationDiagnosticOutcome::from_result(&result),
                    );
                    self.mutation_in_flight = false;
                    match result {
                        Ok(result) => {
                            if let Some(snapshot) = apply_user_mutation_result(
                                action,
                                &result,
                                &expectation,
                                &self.snapshot,
                            ) {
                                let task_reminder_persisted = match (action, &expectation, &result)
                                {
                                    (
                                        MutationAction::TaskCreation | MutationAction::TaskEdit,
                                        MutationExpectation::TaskSave(expected),
                                        GoogleMutationResult::TaskVerified(task),
                                    ) if task_matches_save_expectation(task, expected) => {
                                        Some(self.apply_task_reminder_choice(
                                            task,
                                            expected.local_reminder_at,
                                        ))
                                    }
                                    _ => None,
                                };
                                let metadata_migration_failed =
                                    match (action, &expectation, &result) {
                                        (
                                            MutationAction::TaskMove,
                                            MutationExpectation::TaskMove(expected),
                                            GoogleMutationResult::TaskVerified(moved),
                                        ) => prepare_verified_task_move_metadata(
                                            self.identity.as_deref(),
                                            self.task_metadata_store.as_ref().map(|store| {
                                                store.as_ref() as &dyn LocalTaskMetadataStoring
                                            }),
                                            &expected.source,
                                            moved,
                                        )
                                        .is_err(),
                                        _ => false,
                                    };
                                let persistence_failed = !self.snapshot_persistence_available
                                    || self.snapshot_store.commit(&snapshot).is_err();
                                self.snapshot = snapshot;
                                if matches!(action, MutationAction::TaskMove) {
                                    self.sync_task_favorites(false);
                                }
                                self.status = WorkspaceUiStatus::Ready;
                                self.feedback = if metadata_migration_failed {
                                    Some(
                                        "Задача перенесена, но локальные напоминание и избранное не удалось подготовить для нового списка.".to_owned(),
                                    )
                                } else {
                                    persistence_failed.then(|| match action {
                                        MutationAction::CalendarCreation => {
                                            "Календарь создан, но локальный снимок не сохранится надёжно."
                                                .to_owned()
                                        }
                                        MutationAction::TaskCompletion
                                        | MutationAction::TaskReorder
                                        | MutationAction::TaskMove
                                        | MutationAction::TaskCreation
                                        | MutationAction::TaskEdit
                                        | MutationAction::TaskDeletion => {
                                            "Изменение задачи подтверждено в Google, но локальный снимок не сохранится надёжно."
                                                .to_owned()
                                        }
                                        MutationAction::EventCreation
                                        | MutationAction::EventEdit
                                        | MutationAction::EventMove => {
                                            "Событие сохранено в Google, но локальный снимок не сохранится надёжно."
                                                .to_owned()
                                        }
                                        MutationAction::EventDeletion => {
                                            "Событие удалено из Google, но локальный снимок не сохранится надёжно."
                                                .to_owned()
                                        }
                                        MutationAction::TaskListCreation
                                        | MutationAction::TaskListEdit => {
                                            "Список сохранён в Google, но локальный снимок не сохранится надёжно."
                                                .to_owned()
                                        }
                                        MutationAction::TaskListDeletion => {
                                            "Список удалён из Google, но локальный снимок не сохранится надёжно."
                                                .to_owned()
                                        }
                                    })
                                };
                                match action {
                                    MutationAction::CalendarCreation => {
                                        self.product_ui.calendar_creation_verified();
                                        // Refresh calendarList and events instead of
                                        // treating a new calendar as loaded forever.
                                        self.refresh_after_mutation = true;
                                    }
                                    MutationAction::TaskCreation => {
                                        self.product_ui.task_save_finished(true);
                                        if task_reminder_persisted == Some(false) {
                                            self.feedback = Some(
                                                "Задача сохранена, но локальное напоминание не удалось сохранить."
                                                    .to_owned(),
                                            );
                                        }
                                    }
                                    MutationAction::TaskEdit => {
                                        self.product_ui.task_save_finished(true);
                                        if task_reminder_persisted == Some(false) {
                                            self.feedback = Some(
                                                "Задача сохранена, но локальное напоминание не удалось сохранить."
                                                    .to_owned(),
                                            );
                                        }
                                    }
                                    MutationAction::TaskDeletion => {
                                        if let MutationExpectation::TaskDelete(identity) =
                                            &expectation
                                            && !self.snapshot.tasks.iter().any(|task| {
                                                !task.deleted && task.id == identity.task_id
                                            })
                                        {
                                            self.cancel_task_reminder_after_verified_change(
                                                identity.task_id.clone(),
                                                true,
                                                None,
                                            );
                                        }
                                        self.product_ui.task_delete_finished(true)
                                    }
                                    MutationAction::EventCreation | MutationAction::EventEdit => {
                                        let reminder_saved = match (&expectation, &result) {
                                            (
                                                MutationExpectation::EventSave(expected),
                                                GoogleMutationResult::EventVerified(event),
                                            ) => self.apply_event_reminder_choice(
                                                event,
                                                expected.local_reminder_at,
                                            ),
                                            _ => false,
                                        };
                                        self.product_ui.event_save_finished(reminder_saved);
                                    }
                                    MutationAction::EventMove => {
                                        self.event_move_preview = None;
                                    }
                                    MutationAction::EventDeletion => {
                                        if let MutationExpectation::EventDelete(identity) =
                                            &expectation
                                        {
                                            self.cancel_deleted_event_reminder(identity.clone());
                                        }
                                        self.product_ui.event_delete_finished(true)
                                    }
                                    MutationAction::TaskListCreation
                                    | MutationAction::TaskListEdit => {
                                        let selected_id = match &result {
                                            GoogleMutationResult::TaskListVerified(list) => {
                                                Some(list.id.clone())
                                            }
                                            _ => None,
                                        };
                                        self.product_ui.task_list_save_finished(true, selected_id);
                                    }
                                    MutationAction::TaskListDeletion => {
                                        self.product_ui.task_list_delete_finished(true)
                                    }
                                    MutationAction::TaskCompletion => {
                                        if let (
                                            MutationExpectation::TaskCompletion(expected),
                                            GoogleMutationResult::TaskVerified(task),
                                        ) = (&expectation, &result)
                                            && expected.completed
                                            && task.selection_identity() == expected.identity
                                            && task.completed
                                            && !task.deleted
                                        {
                                            self.cancel_task_reminder_after_verified_change(
                                                expected.identity.task_id.clone(),
                                                false,
                                                None,
                                            );
                                        }
                                    }
                                    MutationAction::TaskMove => {
                                        if !metadata_migration_failed
                                            && let (
                                                MutationExpectation::TaskMove(expected),
                                                GoogleMutationResult::TaskVerified(destination),
                                            ) = (&expectation, &result)
                                            && expected.source.task_id != destination.id
                                        {
                                            self.finish_task_move_reminder_migration(
                                                &expected.source,
                                                destination,
                                            );
                                        }
                                    }
                                    MutationAction::TaskReorder => {}
                                }
                            } else {
                                self.mutation_recovery_complete = false;
                                self.feedback = Some(
                                    "Google подтвердил изменение, но локальный результат нельзя применить; сверка обязательна."
                                        .to_owned(),
                                );
                                match action {
                                    MutationAction::CalendarCreation => {
                                        self.product_ui.calendar_creation_verifying();
                                    }
                                    MutationAction::TaskCreation | MutationAction::TaskEdit => {
                                        if let MutationExpectation::TaskSave(expected) = expectation
                                        {
                                            self.pending_task_save_recovery = Some(expected);
                                        }
                                    }
                                    MutationAction::TaskDeletion => {
                                        if let MutationExpectation::TaskDelete(identity) =
                                            expectation
                                        {
                                            self.pending_task_delete_recovery = Some(identity);
                                        }
                                    }
                                    MutationAction::TaskReorder | MutationAction::TaskMove => {
                                        self.pending_task_ordering_recovery =
                                            Some((action, expectation));
                                    }
                                    MutationAction::EventCreation | MutationAction::EventEdit => {
                                        self.product_ui.event_save_finished(false);
                                        if let MutationExpectation::EventSave(expected) =
                                            expectation
                                        {
                                            self.pending_event_save_recovery = Some(expected);
                                        }
                                    }
                                    MutationAction::EventDeletion => {
                                        if let MutationExpectation::EventDelete(identity) =
                                            expectation
                                        {
                                            self.pending_event_delete_recovery = Some(identity);
                                        }
                                    }
                                    MutationAction::TaskListCreation
                                    | MutationAction::TaskListEdit => {
                                        self.product_ui.task_list_save_finished(false, None);
                                        if let MutationExpectation::TaskListSave(expected) =
                                            expectation
                                        {
                                            self.pending_task_list_save_recovery = Some(expected);
                                        }
                                    }
                                    MutationAction::TaskListDeletion => {
                                        if let MutationExpectation::TaskListDelete(identity) =
                                            expectation
                                        {
                                            self.pending_task_list_delete_recovery = Some(identity);
                                        }
                                    }
                                    MutationAction::TaskCompletion | MutationAction::EventMove => {}
                                }
                                self.start_pending_recovery();
                            }
                            if self.refresh_after_mutation {
                                self.refresh_after_mutation = false;
                                self.start_refresh();
                            }
                        }
                        Err(error) => {
                            let submitted_or_unknown = mutation_may_need_recovery(&error);
                            if matches!(action, MutationAction::EventMove) && !submitted_or_unknown
                            {
                                // This attempt cannot have been applied. Restore from the
                                // original verified snapshot, without copying preview times.
                                self.event_move_preview = None;
                            }
                            match (action, expectation) {
                                (
                                    MutationAction::CalendarCreation,
                                    MutationExpectation::CalendarSave(_),
                                ) => {
                                    if submitted_or_unknown {
                                        self.product_ui.calendar_creation_verifying();
                                    } else {
                                        self.product_ui.calendar_creation_failed(format!(
                                            "Календарь не создан: {error}."
                                        ));
                                    }
                                }
                                (
                                    MutationAction::TaskCreation | MutationAction::TaskEdit,
                                    MutationExpectation::TaskSave(expected),
                                ) => {
                                    if submitted_or_unknown {
                                        self.pending_task_save_recovery = Some(expected);
                                    } else {
                                        self.product_ui.task_save_finished(false);
                                    }
                                }
                                (
                                    MutationAction::TaskDeletion,
                                    MutationExpectation::TaskDelete(identity),
                                ) => {
                                    if submitted_or_unknown {
                                        self.pending_task_delete_recovery = Some(identity);
                                    } else {
                                        self.product_ui.task_delete_finished(false);
                                    }
                                }
                                (
                                    MutationAction::TaskReorder,
                                    MutationExpectation::TaskReorder(expected),
                                ) => {
                                    if submitted_or_unknown {
                                        self.pending_task_ordering_recovery = Some((
                                            action,
                                            MutationExpectation::TaskReorder(expected),
                                        ));
                                    }
                                }
                                (
                                    MutationAction::TaskMove,
                                    MutationExpectation::TaskMove(expected),
                                ) => {
                                    if submitted_or_unknown {
                                        self.pending_task_ordering_recovery =
                                            Some((action, MutationExpectation::TaskMove(expected)));
                                    }
                                }
                                (
                                    MutationAction::EventCreation | MutationAction::EventEdit,
                                    MutationExpectation::EventSave(expected),
                                ) => {
                                    if submitted_or_unknown {
                                        self.pending_event_save_recovery = Some(expected);
                                    }
                                    self.product_ui.event_save_finished(false);
                                }
                                (
                                    MutationAction::EventDeletion,
                                    MutationExpectation::EventDelete(identity),
                                ) => {
                                    if submitted_or_unknown {
                                        self.pending_event_delete_recovery = Some(identity);
                                    } else {
                                        self.product_ui.event_delete_finished(false);
                                    }
                                }
                                (
                                    MutationAction::TaskListCreation | MutationAction::TaskListEdit,
                                    MutationExpectation::TaskListSave(expected),
                                ) => {
                                    if submitted_or_unknown {
                                        self.pending_task_list_save_recovery = Some(expected);
                                    } else {
                                        self.product_ui.task_list_save_finished(false, None);
                                    }
                                }
                                (
                                    MutationAction::TaskListDeletion,
                                    MutationExpectation::TaskListDelete(identity),
                                ) => {
                                    if submitted_or_unknown {
                                        self.pending_task_list_delete_recovery = Some(identity);
                                    } else {
                                        self.product_ui.task_list_delete_finished(false);
                                    }
                                }
                                (
                                    MutationAction::TaskCompletion,
                                    MutationExpectation::TaskCompletion(expected),
                                ) if submitted_or_unknown => {
                                    self.pending_task_completion_recovery = Some(expected);
                                }
                                (
                                    MutationAction::TaskCompletion,
                                    MutationExpectation::TaskCompletion(_),
                                ) => {}
                                _ => {}
                            }
                            self.mutation_recovery_complete = false;
                            let resource = match action {
                                MutationAction::CalendarCreation => "календаря",
                                MutationAction::TaskCompletion
                                | MutationAction::TaskReorder
                                | MutationAction::TaskMove
                                | MutationAction::TaskCreation
                                | MutationAction::TaskEdit
                                | MutationAction::TaskDeletion => "задачи",
                                MutationAction::EventCreation
                                | MutationAction::EventEdit
                                | MutationAction::EventMove
                                | MutationAction::EventDeletion => "события",
                                MutationAction::TaskListCreation
                                | MutationAction::TaskListEdit
                                | MutationAction::TaskListDeletion => "списка задач",
                            };
                            self.feedback = Some(if matches!(action, MutationAction::EventMove) {
                                if submitted_or_unknown {
                                    "Google ещё не подтвердил перенос. Проверяем результат без повторной записи.".to_owned()
                                } else {
                                    format!(
                                        "Не удалось перенести событие. Прежнее время восстановлено: {error}."
                                    )
                                }
                            } else {
                                format!(
                                    "Не удалось подтвердить изменение {resource}: {error}. Перед следующей записью будет выполнена сверка."
                                )
                            });
                            self.start_pending_recovery();
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn active_notification_namespace(&self) -> String {
        self.identity.clone().unwrap_or_else(|| "gws".to_owned())
    }

    fn automatic_notification_is_current(
        &self,
        generation: u64,
        namespace: &str,
        require_enabled: bool,
    ) -> bool {
        generation == self.automatic_notification_generation
            && self.active_notification_namespace() == namespace
            && (!require_enabled
                || self
                    .notification_preferences
                    .automatic_notifications_enabled)
    }

    fn invalidate_automatic_notification_work(&mut self) -> u64 {
        if let Some(cancellation) = &self.automatic_notification_cancellation {
            cancellation.cancel();
        }
        self.automatic_notification_cancellation = None;
        self.automatic_notification_generation =
            self.automatic_notification_generation.wrapping_add(1);
        self.automatic_notification_refresh_in_flight = false;
        self.automatic_notification_last_refresh = Some(std::time::Instant::now());
        self.automatic_notification_generation
    }

    fn refresh_automatic_notifications_or_cleanup(&mut self) {
        if self
            .notification_preferences
            .automatic_notifications_enabled
        {
            if self.identity.is_none() {
                self.product_ui.set_automatic_notification_status(
                    "Подключите Google, чтобы обновлять уведомления календаря.",
                );
            } else {
                self.start_automatic_authorization_check();
            }
        } else {
            let namespace = self.active_notification_namespace();
            let generation = self.invalidate_automatic_notification_work();
            self.start_automatic_profile_cleanup(generation, namespace);
        }
    }

    fn start_automatic_authorization_check(&mut self) {
        if !self
            .notification_preferences
            .automatic_notifications_enabled
            || self.identity.is_none()
            || self.automatic_notification_refresh_in_flight
        {
            return;
        }
        let namespace = self.active_notification_namespace();
        let generation = self.invalidate_automatic_notification_work();
        self.automatic_notification_refresh_in_flight = true;
        self.product_ui
            .set_automatic_notification_status("Проверяем разрешение macOS…");
        let sender = self.sender.clone();
        self.notification_center.status(Box::new(move |result| {
            let _ = sender.send(BackgroundMessage::AutomaticAuthorization {
                generation,
                namespace,
                result,
            });
        }));
    }

    fn start_automatic_google_read(&mut self, generation: u64, namespace: String) {
        if !self.automatic_notification_is_current(generation, &namespace, true) {
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            self.automatic_notification_refresh_in_flight = false;
            self.product_ui.set_automatic_notification_status(
                "Подключите Google, чтобы обновлять уведомления календаря.",
            );
            return;
        };
        let cancellation = Arc::new(OperationCancellation::new());
        self.automatic_notification_cancellation = Some(Arc::clone(&cancellation));
        let range = automatic_notification_read_range(Utc::now(), self.time_zone);
        let sender = self.sender.clone();
        let executor = Arc::clone(&session.executor);
        thread::spawn(move || {
            let result = read_automatic_calendar_notifications(
                executor.as_ref(),
                &range,
                cancellation.as_ref(),
            );
            let _ = sender.send(BackgroundMessage::AutomaticRead {
                generation,
                namespace,
                result,
            });
        });
    }

    fn schedule_automatic_upserts(
        &self,
        generation: u64,
        namespace: String,
        reconciliation: AutomaticNotificationReconciliation,
    ) {
        let count = reconciliation.upsert_requests.len();
        if count == 0 {
            let _ = self.sender.send(BackgroundMessage::AutomaticUpserts {
                generation,
                namespace,
                reconciliation,
                result: Ok(()),
            });
            return;
        }
        let requests = reconciliation.upsert_requests.clone();
        let batch = Arc::new(Mutex::new(AutomaticUpsertBatch {
            remaining: count,
            failure: None,
            reconciliation: Some(reconciliation),
        }));
        for request in requests {
            let batch = Arc::clone(&batch);
            let sender = self.sender.clone();
            let namespace = namespace.clone();
            self.notification_center.schedule(
                to_notification_request(&request),
                Box::new(move |result| {
                    let mut batch = batch
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Err(error) = result
                        && batch.failure.is_none()
                    {
                        batch.failure = Some(error);
                    }
                    batch.remaining -= 1;
                    if batch.remaining == 0 {
                        let result = batch.failure.map_or(Ok(()), Err);
                        let Some(reconciliation) = batch.reconciliation.take() else {
                            return;
                        };
                        drop(batch);
                        let _ = sender.send(BackgroundMessage::AutomaticUpserts {
                            generation,
                            namespace,
                            reconciliation,
                            result,
                        });
                    }
                }),
            );
        }
    }

    fn start_automatic_profile_cleanup(&mut self, generation: u64, namespace: String) {
        self.automatic_notification_refresh_in_flight = true;
        self.product_ui
            .set_automatic_notification_status("Отменяем уведомления этого профиля…");
        let sender = self.sender.clone();
        self.notification_center
            .pending_owned(Box::new(move |result| {
                let _ = sender.send(BackgroundMessage::AutomaticCleanupCandidates {
                    generation,
                    namespace,
                    result,
                });
            }));
    }

    fn event_reminder_is_current(&self, generation: u64, namespace: &str) -> bool {
        generation == self.event_reminder_generation && self.identity.as_deref() == Some(namespace)
    }

    fn start_event_reminder_reconciliation(&mut self) {
        let Some(namespace) = self.identity.clone() else {
            return;
        };
        if namespace == "gws" || namespace == "demo" {
            return;
        }
        let Some(store) = self.event_reminder_store.as_ref() else {
            return;
        };
        let Ok(records) = store.all() else {
            self.feedback = Some("Не удалось прочитать локальные напоминания событий.".to_owned());
            return;
        };
        if records.is_empty() {
            return;
        }
        self.event_reminder_generation = self.event_reminder_generation.wrapping_add(1);
        let generation = self.event_reminder_generation;
        let sender = self.sender.clone();
        self.notification_center.status(Box::new(move |result| {
            let _ = sender.send(BackgroundMessage::EventReminderReconcileStatus {
                generation,
                namespace,
                result,
            });
        }));
    }

    fn task_reminder_is_current(&self, generation: u64, namespace: &str) -> bool {
        generation == self.task_reminder_generation && self.identity.as_deref() == Some(namespace)
    }

    fn start_task_reminder_reconciliation(&mut self, authoritative: bool) {
        let Some(namespace) = self.identity.clone() else {
            return;
        };
        if namespace == "gws" || namespace == "demo" {
            return;
        }
        let Some(store) = self.task_metadata_store.as_ref() else {
            return;
        };
        let (migrations, migration_state_available) =
            match store.pending_verified_migrations(&namespace) {
                Ok(migrations) => (migrations, true),
                Err(_) => {
                    self.feedback =
                        Some("Не удалось прочитать восстановление переносов задач.".to_owned());
                    (Vec::new(), false)
                }
            };
        let reminder_identities = match store.reminder_task_ids(&namespace) {
            Ok(identities) => identities,
            Err(_) => {
                self.feedback =
                    Some("Не удалось прочитать локальные напоминания задач.".to_owned());
                HashSet::new()
            }
        };
        let tasks = reminder_identities
            .iter()
            .filter_map(|stored_identity| {
                let mut candidates = self
                    .snapshot
                    .tasks
                    .iter()
                    .filter(|task| task.id == stored_identity.legacy_task_id());
                let task = candidates.next()?;
                candidates.next().is_none().then(|| task.clone())
            })
            .collect::<Vec<_>>();
        let protected_source_ids = migrations
            .iter()
            .map(|migration| migration.source().legacy_task_id().to_owned())
            .collect::<HashSet<_>>();
        self.task_reminder_generation = self.task_reminder_generation.wrapping_add(1);
        let generation = self.task_reminder_generation;
        for migration in migrations {
            self.cancel_task_move_notification(generation, namespace.clone(), migration);
        }
        if authoritative && migration_state_available {
            let present_task_ids = self
                .snapshot
                .tasks
                .iter()
                .filter(|task| !task.deleted)
                .map(|task| task.id.as_str())
                .collect::<HashSet<_>>();
            for stored_identity in &reminder_identities {
                if !present_task_ids.contains(stored_identity.legacy_task_id())
                    && !protected_source_ids.contains(stored_identity.legacy_task_id())
                {
                    self.cancel_task_reminder(
                        generation,
                        namespace.clone(),
                        stored_identity.legacy_task_id().to_owned(),
                        true,
                        None,
                    );
                }
            }
        }
        if tasks.is_empty() {
            // A missing task in a cached or incomplete snapshot is not proof
            // that its local reminder should be deleted.
            return;
        }
        let sender = self.sender.clone();
        self.notification_center.status(Box::new(move |result| {
            let _ = sender.send(BackgroundMessage::TaskReminderReconcileStatus {
                generation,
                namespace,
                tasks,
                result,
            });
        }));
    }

    fn start_task_reminder_exact_reads(
        &mut self,
        generation: u64,
        namespace: String,
        tasks: Vec<GoogleTask>,
        authorization: NotificationAuthorization,
    ) {
        if !self.task_reminder_is_current(generation, &namespace) {
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            return;
        };
        let executor = Arc::clone(&session.executor);
        let sender = self.sender.clone();
        thread::spawn(move || {
            let observations = read_local_task_reminders_exact(executor.as_ref(), &tasks);
            let _ = sender.send(BackgroundMessage::TaskReminderReconcileRead {
                generation,
                namespace,
                authorization,
                observations,
            });
        });
    }

    fn apply_task_reminder_choice(
        &mut self,
        task: &GoogleTask,
        fire_date: Option<DateTime<Utc>>,
    ) -> bool {
        let Some(namespace) = self.identity.clone() else {
            self.feedback =
                Some("Подключите профиль Google для локальных напоминаний задач.".to_owned());
            return false;
        };
        if namespace == "gws" || namespace == "demo" {
            if fire_date.is_none() {
                return true;
            }
            self.feedback = Some("Локальные напоминания недоступны для этого профиля.".to_owned());
            return false;
        }
        let Some(store) = self.task_metadata_store.as_ref() else {
            self.feedback =
                Some("Не удалось открыть хранилище локальных напоминаний задач.".to_owned());
            return false;
        };
        let identity = match LocalTaskMetadataIdentity::new(&namespace, task.id.clone()) {
            Ok(identity) => identity,
            Err(_) => return false,
        };
        let previous = match store.metadata(&identity) {
            Ok(metadata) => metadata,
            Err(_) => return false,
        };
        if store
            .set(
                &identity,
                LocalTaskMetadata {
                    reminder_at: fire_date,
                    favorite: previous.favorite,
                },
            )
            .is_err()
        {
            return false;
        }
        self.task_reminder_generation = self.task_reminder_generation.wrapping_add(1);
        let generation = self.task_reminder_generation;
        let request = fire_date.and_then(|date| {
            (!task.completed && !task.deleted && date > Utc::now())
                .then(|| {
                    task_reminder_request_for_transport(
                        &namespace,
                        task,
                        date,
                        self.active_transport,
                    )
                    .ok()
                })
                .flatten()
        });
        if let Some(request) = request {
            self.request_task_reminder_schedule(
                generation,
                namespace,
                task.clone(),
                request,
                true,
                false,
            );
        } else {
            self.cancel_task_reminder(
                generation,
                namespace,
                task.id.clone(),
                false,
                fire_date.map(|_| {
                    "Напоминание сохранено; уведомление не запланировано для завершённой или прошедшей задачи."
                }),
            );
        }
        true
    }

    fn request_task_reminder_schedule(
        &self,
        generation: u64,
        namespace: String,
        task: GoogleTask,
        request: NotificationRequest,
        allow_permission_request: bool,
        permission_request_attempted: bool,
    ) {
        let sender = self.sender.clone();
        self.notification_center.status(Box::new(move |result| {
            let _ = sender.send(BackgroundMessage::TaskReminderStatus {
                generation,
                namespace,
                task: Box::new(task),
                request,
                permission_request_attempted,
                allow_permission_request,
                result,
            });
        }));
    }

    fn cancel_task_pending_then_schedule(
        &self,
        generation: u64,
        namespace: String,
        task: GoogleTask,
        request: NotificationRequest,
    ) {
        let identifier = request.identifier.clone();
        let task_id = task.id.clone();
        let sender = self.sender.clone();
        self.notification_center.cancel(
            identifier,
            Box::new(move |result| {
                let _ = sender.send(BackgroundMessage::TaskReminderOperation {
                    generation,
                    namespace,
                    task_id,
                    operation: TaskReminderOperationKind::CancelBeforeSchedule { request },
                    result,
                });
            }),
        );
    }

    fn cancel_task_reminder(
        &self,
        generation: u64,
        namespace: String,
        task_id: String,
        remove_metadata: bool,
        feedback: Option<&'static str>,
    ) {
        let Ok(identifier) = scoped_task_reminder_identifier(&namespace, &task_id) else {
            return;
        };
        let sender = self.sender.clone();
        self.notification_center.cancel(
            identifier,
            Box::new(move |result| {
                let _ = sender.send(BackgroundMessage::TaskReminderOperation {
                    generation,
                    namespace,
                    task_id,
                    operation: TaskReminderOperationKind::Cancel {
                        remove_metadata,
                        feedback,
                    },
                    result,
                });
            }),
        );
    }

    fn cancel_task_reminder_after_verified_change(
        &mut self,
        task_id: String,
        remove_metadata: bool,
        feedback: Option<&'static str>,
    ) {
        let Some(namespace) = self.identity.clone() else {
            return;
        };
        if namespace == "gws" || namespace == "demo" {
            return;
        }
        self.task_reminder_generation = self.task_reminder_generation.wrapping_add(1);
        self.cancel_task_reminder(
            self.task_reminder_generation,
            namespace,
            task_id,
            remove_metadata,
            feedback,
        );
    }

    fn install_verified_completed_task_deletes(
        &mut self,
        identities: &[TaskSelectionIdentity],
    ) -> bool {
        if identities.is_empty() {
            return false;
        }
        let updated = snapshot_reducer::apply_completed_task_deletes(identities, &self.snapshot);
        let persistence_failed =
            !self.snapshot_persistence_available || self.snapshot_store.commit(&updated).is_err();
        self.snapshot = updated;
        self.sync_task_favorites(false);

        if let Some(namespace) = self.identity.clone()
            && namespace != "gws"
            && namespace != "demo"
        {
            let remaining_task_ids = self
                .snapshot
                .tasks
                .iter()
                .filter(|task| !task.deleted)
                .map(|task| task.id.clone())
                .collect::<HashSet<_>>();
            let task_ids = identities
                .iter()
                .filter(|identity| !remaining_task_ids.contains(&identity.task_id))
                .map(|identity| identity.task_id.clone())
                .collect::<HashSet<_>>();
            self.task_reminder_generation = self.task_reminder_generation.wrapping_add(1);
            let generation = self.task_reminder_generation;
            for task_id in task_ids {
                self.cancel_task_reminder(generation, namespace.clone(), task_id, true, None);
            }
        }
        persistence_failed
    }

    fn cancel_task_move_notification(
        &self,
        generation: u64,
        namespace: String,
        migration: LocalTaskMetadataMigration,
    ) {
        let task_id = migration.source().legacy_task_id().to_owned();
        let Ok(identifier) = scoped_task_reminder_identifier(&namespace, &task_id) else {
            return;
        };
        let sender = self.sender.clone();
        self.notification_center.cancel(
            identifier,
            Box::new(move |result| {
                let _ = sender.send(BackgroundMessage::TaskReminderOperation {
                    generation,
                    namespace,
                    task_id,
                    operation: TaskReminderOperationKind::FinishMoveMigration { migration },
                    result,
                });
            }),
        );
    }

    fn finish_task_move_reminder_migration(
        &mut self,
        source: &TaskSelectionIdentity,
        destination: &GoogleTask,
    ) {
        if source.task_id == destination.id {
            return;
        }
        let Some(namespace) = self.identity.clone() else {
            return;
        };
        let Some(store) = self.task_metadata_store.as_ref() else {
            self.feedback = Some(
                "Локальные настройки переноса сохранены, но cleanup-координатор недоступен."
                    .to_owned(),
            );
            return;
        };
        let migration = LocalTaskMetadataMigration::new(
            match LocalTaskMetadataIdentity::new(namespace.clone(), source.task_id.clone()) {
                Ok(identity) => identity,
                Err(_) => return,
            },
            match LocalTaskMetadataIdentity::new(namespace.clone(), destination.id.clone()) {
                Ok(identity) => identity,
                Err(_) => return,
            },
        );
        let Ok(migration) = migration else {
            return;
        };
        if store.record_verified_migration(&migration).is_err() {
            self.feedback = Some(
                "Перенос подтверждён, но восстановление отмены старого напоминания не удалось сохранить."
                    .to_owned(),
            );
            return;
        }
        self.task_reminder_generation = self.task_reminder_generation.wrapping_add(1);
        self.cancel_task_move_notification(self.task_reminder_generation, namespace, migration);
    }

    fn start_event_reminder_exact_reads(
        &mut self,
        generation: u64,
        namespace: String,
        authorization: NotificationAuthorization,
    ) {
        if !self.event_reminder_is_current(generation, &namespace) {
            return;
        }
        let (Some(session), Some(store)) = (
            self.transport_session.clone(),
            self.event_reminder_store.as_ref(),
        ) else {
            return;
        };
        let Ok(records) = store.all() else {
            self.feedback = Some("Не удалось прочитать локальные напоминания событий.".to_owned());
            return;
        };
        if records.is_empty() {
            return;
        }
        let executor = Arc::clone(&session.executor);
        let sender = self.sender.clone();
        thread::spawn(move || {
            let read = read_local_event_reminders_exact(executor.as_ref(), &records);
            let _ = sender.send(BackgroundMessage::EventReminderReconcileRead {
                generation,
                namespace,
                authorization,
                read,
            });
        });
    }

    fn execute_event_reminder_actions(
        &mut self,
        generation: u64,
        namespace: String,
        actions: Vec<EventReminderAction>,
    ) {
        let records = self
            .event_reminder_store
            .as_ref()
            .and_then(|store| store.all().ok())
            .unwrap_or_default();
        for action in actions {
            match action {
                EventReminderAction::Schedule(request) => {
                    self.cancel_event_pending_then_schedule(generation, namespace.clone(), request);
                }
                EventReminderAction::CancelNotification(identifier) => {
                    let Some(identity) = records.iter().find_map(|record| {
                        scoped_event_reminder_identifier(&namespace, &record.identity)
                            .ok()
                            .filter(|candidate| candidate == &identifier)
                            .map(|_| record.identity.clone())
                    }) else {
                        continue;
                    };
                    self.cancel_event_reminder(
                        generation,
                        namespace.clone(),
                        identity,
                        false,
                        None,
                        None,
                    );
                }
                EventReminderAction::CancelAndRemoveMetadata {
                    identifier,
                    identity,
                } => {
                    let scoped_identifier =
                        scoped_event_reminder_identifier(&namespace, &identity).ok();
                    if scoped_identifier.as_deref() != Some(identifier.as_str()) {
                        continue;
                    }
                    self.cancel_event_reminder(
                        generation,
                        namespace.clone(),
                        identity,
                        true,
                        None,
                        None,
                    );
                }
            }
        }
    }

    fn apply_event_reminder_choice(
        &mut self,
        event: &CalendarEvent,
        fire_date: Option<DateTime<Utc>>,
    ) -> bool {
        let Some(namespace) = self.identity.clone() else {
            self.feedback =
                Some("Подключите профиль Google для локальных напоминаний событий.".to_owned());
            return false;
        };
        if namespace == "gws" || namespace == "demo" {
            if fire_date.is_none() {
                return true;
            }
            self.feedback = Some("Локальные напоминания недоступны для этого профиля.".to_owned());
            return false;
        }
        let Some(store) = self.event_reminder_store.as_ref() else {
            self.feedback =
                Some("Не удалось открыть хранилище локальных напоминаний событий.".to_owned());
            return false;
        };
        let previous = if fire_date.is_none() {
            store.record(&event.identity()).ok().flatten()
        } else {
            None
        };
        let request = match save_event_reminder_metadata(
            store.as_ref(),
            &namespace,
            event,
            fire_date,
            Utc::now(),
        ) {
            Ok(request) => request,
            Err(_) => {
                self.feedback =
                    Some("Не удалось сохранить локальное напоминание события.".to_owned());
                return false;
            }
        };
        self.event_reminder_generation = self.event_reminder_generation.wrapping_add(1);
        let generation = self.event_reminder_generation;
        match request {
            Some(request) => {
                let identity = event.identity();
                let sender = self.sender.clone();
                self.notification_center.status(Box::new(move |result| {
                    let _ = sender.send(BackgroundMessage::EventReminderStatus {
                        generation,
                        namespace,
                        identity,
                        request,
                        permission_request_attempted: false,
                        result,
                    });
                }));
            }
            None => {
                self.cancel_event_reminder(
                    generation,
                    namespace,
                    event.identity(),
                    false,
                    previous,
                    None,
                );
            }
        }
        true
    }

    fn cancel_event_pending_then_schedule(
        &mut self,
        generation: u64,
        namespace: String,
        request: NotificationRequest,
    ) {
        let identifier = request.identifier.clone();
        let sender = self.sender.clone();
        self.notification_center.cancel(
            identifier,
            Box::new(move |result| {
                let _ = sender.send(BackgroundMessage::EventReminderOperation {
                    generation,
                    namespace,
                    operation: EventReminderOperation::CancelBeforeSchedule { request },
                    result,
                });
            }),
        );
    }

    fn cancel_event_reminder(
        &mut self,
        generation: u64,
        namespace: String,
        identity: CalendarEventIdentity,
        remove_metadata: bool,
        restore_on_failure: Option<LocalEventReminderRecord>,
        feedback: Option<&'static str>,
    ) {
        let identifier = match scoped_event_reminder_identifier(&namespace, &identity) {
            Ok(identifier) => identifier,
            Err(_) => return,
        };
        let sender = self.sender.clone();
        self.notification_center.cancel(
            identifier,
            Box::new(move |result| {
                let _ = sender.send(BackgroundMessage::EventReminderOperation {
                    generation,
                    namespace,
                    operation: EventReminderOperation::Cancel {
                        identity,
                        remove_metadata,
                        restore_on_failure,
                        feedback,
                    },
                    result,
                });
            }),
        );
    }

    fn cancel_deleted_event_reminder(&mut self, identity: CalendarEventIdentity) {
        let Some(namespace) = self.identity.clone() else {
            return;
        };
        if namespace == "gws" || namespace == "demo" {
            return;
        }
        self.event_reminder_generation = self.event_reminder_generation.wrapping_add(1);
        self.cancel_event_reminder(
            self.event_reminder_generation,
            namespace,
            identity,
            true,
            None,
            None,
        );
    }

    fn finish_automatic_refresh(&mut self, reconciliation: &AutomaticNotificationReconciliation) {
        self.automatic_notification_refresh_in_flight = false;
        if reconciliation.failed_calendar_count > 0 {
            self.product_ui.set_automatic_notification_status(format!(
                "Уведомления обновлены частично: ошибка чтения {} календарей.",
                reconciliation.failed_calendar_count
            ));
        } else if reconciliation.protected_event_count > 0 {
            self.product_ui.set_automatic_notification_status(
                "Уведомления обновлены; расписание с неизвестными настройками сохранено.",
            );
        } else {
            self.product_ui
                .set_automatic_notification_status("Автоматические уведомления обновлены.");
        }
    }

    fn update_automatic_notification_preference(&mut self, enabled: bool) {
        if enabled
            == self
                .notification_preferences
                .automatic_notifications_enabled
        {
            return;
        }
        let preferences = NotificationPreferences {
            automatic_notifications_enabled: enabled,
        };
        let Some(store) = &self.notification_preferences_store else {
            self.feedback = Some("Не удалось сохранить настройки уведомлений.".to_owned());
            self.product_ui.set_automatic_notification_status(
                "Не удалось сохранить настройку; прежнее значение оставлено.",
            );
            return;
        };
        if store.save(preferences).is_err() {
            self.feedback = Some("Не удалось сохранить настройки уведомлений.".to_owned());
            self.product_ui.set_automatic_notification_status(
                "Не удалось сохранить настройку; прежнее значение оставлено.",
            );
            return;
        }
        self.notification_preferences = preferences;
        let status = if enabled {
            "Запрашиваем разрешение macOS…"
        } else {
            "Отменяем уведомления этого профиля…"
        };
        self.product_ui
            .restore_automatic_notification_preferences(enabled, status);
        let generation = self.invalidate_automatic_notification_work();
        let namespace = self.active_notification_namespace();
        if enabled {
            self.automatic_notification_refresh_in_flight = true;
            self.automatic_notification_last_refresh = Some(std::time::Instant::now());
            let sender = self.sender.clone();
            self.notification_center
                .request_permission(Box::new(move |result| {
                    let _ = sender.send(BackgroundMessage::AutomaticPermission {
                        generation,
                        namespace,
                        result,
                    });
                }));
        } else {
            self.start_automatic_profile_cleanup(generation, namespace);
        }
    }

    fn maybe_refresh_automatic_notifications(&mut self) {
        if !self
            .notification_preferences
            .automatic_notifications_enabled
            || self.identity.is_none()
            || self.automatic_notification_refresh_in_flight
            || self
                .automatic_notification_last_refresh
                .is_some_and(|last| last.elapsed() < AUTOMATIC_NOTIFICATION_REFRESH_INTERVAL)
        {
            return;
        }
        self.start_automatic_authorization_check();
    }

    fn persist_app_preferences(&mut self) {
        self.app_preferences
            .save(self.app_preferences_storage.as_mut());
    }

    fn save_workspace_shortcut_binding(
        &mut self,
        action: WorkspaceShortcutAction,
        binding: WorkspaceShortcutBinding,
    ) {
        let mut settings = self.product_ui.workspace_shortcut_settings().clone();
        if let Some(problem) = settings.update(binding, action) {
            self.feedback = Some(problem);
            return;
        }
        self.persist_workspace_shortcuts(settings);
    }

    fn reset_workspace_shortcuts(&mut self) {
        self.persist_workspace_shortcuts(WorkspaceShortcutSettings::default());
    }

    fn persist_workspace_shortcuts(&mut self, settings: WorkspaceShortcutSettings) {
        if self.shortcut_preferences_storage.save(&settings) {
            self.product_ui.restore_workspace_shortcuts(settings);
            self.feedback = None;
        } else {
            self.feedback = Some("Не удалось сохранить сочетания клавиш.".to_owned());
        }
    }

    fn set_diagnostics_enabled(&mut self, enabled: bool) {
        let Some(logger) = &self.diagnostics else {
            self.product_ui
                .set_diagnostics_status("Локальные логи сейчас недоступны.");
            return;
        };
        if logger.is_enabled() == enabled {
            self.product_ui.restore_diagnostics_settings(
                enabled,
                if enabled {
                    "Логи сохраняются только на этом Mac."
                } else {
                    "Логирование отключено."
                },
            );
            return;
        }
        if self.diagnostics_preferences_storage.save_enabled(enabled) {
            logger.set_enabled(enabled);
            self.product_ui.restore_diagnostics_settings(
                enabled,
                if enabled {
                    "Логи сохраняются только на этом Mac."
                } else {
                    "Логирование отключено."
                },
            );
        } else {
            self.product_ui.restore_diagnostics_settings(
                logger.is_enabled(),
                "Не удалось сохранить настройку логирования.",
            );
        }
    }

    fn open_diagnostics_folder(&mut self) {
        let Some(logger) = &self.diagnostics else {
            self.product_ui
                .set_diagnostics_status("Локальные логи сейчас недоступны.");
            return;
        };
        let status = match logger.prepare_directory() {
            Ok(())
                if std::process::Command::new("open")
                    .arg(logger.directory())
                    .spawn()
                    .is_ok() =>
            {
                "Папка логов открыта."
            }
            _ => "Не удалось открыть папку логов.",
        };
        self.product_ui.set_diagnostics_status(status);
    }

    fn clear_diagnostics(&mut self) {
        let Some(logger) = &self.diagnostics else {
            self.product_ui
                .set_diagnostics_status("Локальные логи сейчас недоступны.");
            return;
        };
        match logger.clear_async() {
            Ok(receiver) => {
                self.product_ui.set_diagnostics_status("Очищаем логи…");
                let sender = self.sender.clone();
                let context = self.egui_context.clone();
                thread::spawn(move || {
                    let result = receiver
                        .recv()
                        .map_err(|_| ())
                        .and_then(|result| result.map_err(|_| ()));
                    let _ = sender.send(BackgroundMessage::DiagnosticsCleared { result });
                    context.request_repaint();
                });
            }
            Err(_) => self
                .product_ui
                .set_diagnostics_status("Не удалось очистить логи. Попробуйте ещё раз."),
        }
    }

    fn refresh_notification_runtime_status(&mut self) {
        self.product_ui.begin_notification_runtime_status_refresh();
        let sender = self.sender.clone();
        let egui_context = self.egui_context.clone();
        self.notification_center.status(Box::new(move |result| {
            let _ = sender.send(BackgroundMessage::SettingsNotificationStatus { result });
            egui_context.request_repaint();
        }));
    }

    fn start_external_action(&self, action: ExternalAction) {
        if self.demo_mode {
            return;
        }
        let sender = self.sender.clone();
        let context = self.egui_context.clone();
        thread::spawn(move || {
            let success = run_external_action(action);
            let _ = sender.send(BackgroundMessage::ExternalActionFinished { action, success });
            context.request_repaint();
        });
    }

    fn complete_startup_preferences(&mut self) {
        if self.startup_preferences_storage.mark_completed() {
            self.product_ui.set_startup_preferences_open(false);
            self.product_ui
                .set_onboarding_status("Настройки запуска сохранены.");
        } else {
            self.product_ui
                .set_onboarding_status("Не удалось сохранить завершение настройки запуска.");
        }
    }

    fn set_requested_google_transport(&mut self, product_transport: ProductTransport) {
        let transport = match product_transport {
            ProductTransport::GoogleRest => GoogleTransportKind::Rest,
            ProductTransport::Gws => GoogleTransportKind::Gws,
        };
        if transport == self.active_transport
            && transport == self.google_transport_preferences.requested_transport()
        {
            self.product_ui.set_google_transport_status(
                "Это подключение уже активно. Изменения настроек применятся после перезапуска.",
            );
            return;
        }
        if self.mutation_in_flight
            || self.mutation_recovery_in_progress
            || !self.mutation_recovery_complete
        {
            self.product_ui.set_google_transport_status(
                "Сначала завершите текущую запись и сверку изменений.",
            );
            return;
        }
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        if any_pending_google_mutation_journal_may_exist(home.as_deref()) {
            self.product_ui.set_google_transport_status(
                "Сначала восстановите незавершённое изменение в активном подключении Google.",
            );
            return;
        }
        if transport == GoogleTransportKind::Gws
            && !matches!(
                build_transport_session(
                    transport,
                    &self.google_transport_preferences,
                    self.configuration.as_ref(),
                    self.credential.as_ref(),
                    Arc::clone(&self.http),
                    self.diagnostics.as_ref().map(Arc::clone),
                ),
                Ok(Some(_))
            )
        {
            self.product_ui.set_google_transport_status(
                "gws недоступен. Проверьте путь к исполняемому файлу.",
            );
            return;
        }
        if !self
            .google_transport_preferences_storage
            .save_requested_transport(transport)
        {
            self.product_ui
                .set_google_transport_status("Не удалось сохранить выбор подключения Google.");
            return;
        }
        self.google_transport_preferences
            .set_requested_transport(transport);
        self.product_ui.restore_google_transport_settings(
            product_transport_for(transport),
            self.google_transport_preferences
                .gws_executable()
                .as_user_defaults_value()
                .unwrap_or_default(),
            "Подключение сохранено и будет применено после перезапуска.",
        );
    }

    fn set_gws_executable_path(&mut self, value: &str) {
        let preference = match GwsExecutablePreference::from_configured_path(Some(value)) {
            Ok(preference) => preference,
            Err(_) => {
                self.product_ui.set_google_transport_status(
                    "Укажите абсолютный путь к исполняемому файлу gws.",
                );
                return;
            }
        };
        if GwsExecutableResolver::new().resolve(&preference).is_err() {
            self.product_ui
                .set_google_transport_status("Исполняемый файл gws не найден или недоступен.");
            return;
        }
        if !self
            .google_transport_preferences_storage
            .save_gws_executable(&preference)
        {
            self.product_ui
                .set_google_transport_status("Не удалось сохранить путь к gws.");
            return;
        }
        let path = preference.as_user_defaults_value().unwrap_or_default();
        let _ = self
            .google_transport_preferences
            .set_gws_executable_path(Some(path));
        self.product_ui.restore_google_transport_settings(
            product_transport_for(self.google_transport_preferences.requested_transport()),
            path,
            "gws доступен. Путь сохранён; транспорт применяется после перезапуска.",
        );
    }

    fn check_gws_executable(&mut self) {
        let status = match GwsExecutableResolver::new()
            .resolve(self.google_transport_preferences.gws_executable())
        {
            Ok(_) => "gws доступен. Приложение не запускало его при проверке.",
            Err(_) => "Исполняемый файл gws не найден или недоступен.",
        };
        self.product_ui.set_google_transport_status(status);
    }

    fn refresh_login_item_settings(&mut self) {
        let display = login_item_settings_display(self.login_item_service.as_ref());
        self.product_ui.restore_login_item_settings(
            display.enabled,
            display.available,
            display.status.clone(),
        );
        self.product_ui
            .set_login_item_state(false, display.approval_required, display.status);
    }

    fn set_login_item_enabled(&mut self, enabled: bool) {
        self.product_ui
            .set_login_item_state(true, false, "Изменяем запуск при входе…");
        match self.login_item_service.set_enabled(enabled) {
            Ok(_) => self.refresh_login_item_settings(),
            Err(error) => {
                self.product_ui.set_login_item_state(
                    false,
                    false,
                    login_item_error_message("Не удалось изменить запуск при входе", error),
                );
            }
        }
    }

    fn open_login_item_settings(&mut self) {
        match self.login_item_service.open_settings() {
            Ok(()) => self.feedback = Some("Открыты настройки объектов входа macOS.".to_owned()),
            Err(error) => {
                self.feedback = Some(login_item_error_message(
                    "Не удалось открыть настройки объектов входа macOS",
                    error,
                ));
            }
        }
    }

    fn handle_intent(&mut self, intent: ProductIntent) {
        if self.demo_mode && demo_mode_blocks_intent(&intent) {
            self.feedback =
                Some("В демо-режиме внешние действия и изменения Google отключены.".to_owned());
            return;
        }
        match intent {
            ProductIntent::SignIn => self.start_sign_in(),
            ProductIntent::CancelSignIn => {
                if let Some(cancellation) = &self.sign_in_cancellation {
                    cancellation.cancel();
                }
            }
            ProductIntent::Refresh
            | ProductIntent::GoToToday
            | ProductIntent::NavigateCalendar { .. }
            | ProductIntent::SetCalendarMode(_) => {
                self.start_refresh();
                self.maybe_refresh_automatic_notifications();
            }
            ProductIntent::ToggleCalendarVisibility { .. } => self.start_refresh(),
            ProductIntent::OpenEvent(identity) => {
                if self
                    .event_move_preview
                    .as_ref()
                    .is_none_or(|preview| preview.expected.identity != identity)
                {
                    self.selected_resource = Some(SelectedResource::Event(identity));
                }
            }
            ProductIntent::OpenTask(identity) => {
                self.selected_resource = Some(SelectedResource::Task(identity));
            }
            ProductIntent::EditTask(identity) => self.open_task_editor(&identity),
            ProductIntent::RequestTaskDeletion(identity) => {
                if let Some(task) = self
                    .snapshot
                    .tasks
                    .iter()
                    .find(|task| !task.deleted && task.selection_identity() == identity)
                {
                    self.product_ui.request_task_deletion(task);
                    self.selected_resource = None;
                }
            }
            ProductIntent::SetTaskCompleted {
                identity,
                completed,
            } => self.start_set_task_completed(identity, completed),
            ProductIntent::SetTaskFavorite { identity, favorite } => {
                match update_task_favorite(
                    &mut self.product_ui,
                    &self.snapshot,
                    self.identity.as_deref(),
                    self.task_metadata_store
                        .as_ref()
                        .map(|store| store.as_ref() as &dyn LocalTaskMetadataStoring),
                    &identity,
                    favorite,
                ) {
                    Ok(()) => {}
                    Err(FavoriteUpdateError::ProfileUnavailable) => {
                        self.feedback = Some(
                            "Подключите Google, чтобы сохранять локальное избранное задач."
                                .to_owned(),
                        );
                    }
                    Err(FavoriteUpdateError::TaskUnavailable) => {
                        self.feedback = Some(
                            "Не удалось изменить избранное: задача больше не доступна.".to_owned(),
                        );
                    }
                    Err(FavoriteUpdateError::MetadataStore) => {
                        self.feedback =
                            Some("Не удалось сохранить локальное избранное задач.".to_owned());
                    }
                }
            }
            ProductIntent::SetAutomaticNotificationsEnabled(enabled) => {
                self.update_automatic_notification_preference(enabled)
            }
            ProductIntent::SetAppearance(appearance) => {
                self.app_preferences.appearance = appearance;
                self.persist_app_preferences();
            }
            ProductIntent::SetCalendarWeekStart(week_start) => {
                self.app_preferences.calendar_week_start = week_start;
                self.persist_app_preferences();
            }
            ProductIntent::SaveWorkspaceShortcutBinding { action, binding } => {
                self.save_workspace_shortcut_binding(action, binding)
            }
            ProductIntent::ResetWorkspaceShortcuts => self.reset_workspace_shortcuts(),
            ProductIntent::SetDiagnosticsEnabled(enabled) => self.set_diagnostics_enabled(enabled),
            ProductIntent::OpenDiagnosticsFolder => self.open_diagnostics_folder(),
            ProductIntent::ClearDiagnostics => self.clear_diagnostics(),
            ProductIntent::RefreshNotificationStatus => self.refresh_notification_runtime_status(),
            ProductIntent::ReorderTaskBefore { identity, before } => {
                self.start_reorder_task(identity, before, false)
            }
            ProductIntent::ReorderTaskAfter { identity, after } => {
                self.start_reorder_task(identity, after, true)
            }
            ProductIntent::MoveTaskToBoard {
                identity,
                destination_task_list_id,
            } => self.start_move_task(identity, destination_task_list_id),
            ProductIntent::SaveTask {
                identity,
                task_list_id,
                task,
            } => self.start_save_task(identity, task_list_id, task),
            ProductIntent::SaveTaskList {
                identity,
                task_list,
            } => self.start_save_task_list(identity, task_list),
            ProductIntent::DeleteTaskList { identity } => self.start_delete_task_list(identity),
            ProductIntent::DeleteTask { identity } => self.start_delete_task(identity),
            ProductIntent::DeleteCompletedTasks { identities } => {
                self.start_delete_completed_tasks(identities)
            }
            ProductIntent::MoveCalendarEvent {
                identity,
                start,
                end,
            } => {
                self.start_move_calendar_event(identity, start, end);
            }
            ProductIntent::ResizeCalendarEvent {
                edge,
                identity,
                start,
                end,
            } => {
                self.start_change_calendar_event_times(identity, start, end, Some(edge));
            }
            ProductIntent::SaveEvent {
                identity,
                calendar_id,
                event,
                local_reminder_at,
            } => self.start_save_event(identity, calendar_id, event, local_reminder_at),
            ProductIntent::DeleteEvent { identity } => self.start_delete_event(identity),
            ProductIntent::SaveCalendar(draft) => self.start_save_calendar(draft),
            ProductIntent::RetryCalendarVerification => self.start_pending_recovery(),
            ProductIntent::SignOut => self.sign_out_of_calendar(),
            ProductIntent::OpenSettings => {
                self.product_ui.set_settings_open(true);
                self.refresh_notification_runtime_status();
            }
            ProductIntent::SetGoogleTransport(transport) => {
                self.set_requested_google_transport(transport)
            }
            ProductIntent::SetGwsExecutablePath(path) => self.set_gws_executable_path(&path),
            ProductIntent::CheckGwsExecutable => self.check_gws_executable(),
            ProductIntent::SetAutomaticUpdatesEnabled(enabled) => {
                if !self
                    .startup_preferences_storage
                    .save_automatic_updates_enabled(enabled)
                {
                    self.feedback = Some("Не удалось сохранить настройку обновлений.".to_owned());
                }
            }
            ProductIntent::CheckForUpdates =>
            {
                #[cfg(target_vendor = "apple")]
                if let Some(updater) = &self.native_updater {
                    let allowed = self.upgrade_allowed();
                    updater.sync(
                        self.startup_preferences_storage.automatic_updates_enabled(),
                        allowed,
                    );
                    updater.check_for_updates();
                }
            }
            ProductIntent::SetLoginAtStartup(enabled) => self.set_login_item_enabled(enabled),
            ProductIntent::OpenLoginItemSettings => {
                self.open_login_item_settings();
            }
            ProductIntent::CompleteStartupPreferences => self.complete_startup_preferences(),
            ProductIntent::OpenSupport => self.product_ui.set_support_open(true),
            ProductIntent::OpenSupportPage(provider) => {
                self.start_external_action(ExternalAction::OpenSupport(provider));
            }
            ProductIntent::CopySupportLink(provider) => {
                self.start_external_action(ExternalAction::CopySupportLink(provider));
            }
            ProductIntent::CreateEvent | ProductIntent::CreateTask => {
                self.feedback = Some(
                    "Этот экран будет подключён после завершения следующего этапа миграции."
                        .to_owned(),
                );
            }
            ProductIntent::SelectWorkspace(_)
            | ProductIntent::SetCalendarSearch(_)
            | ProductIntent::SetTaskSearch(_)
            | ProductIntent::SelectTaskList(_)
            | ProductIntent::SetTaskFilter(_) => {}
            ProductIntent::SetTaskPresentation(_) | ProductIntent::SetTaskSort(_) => {
                self.persist_task_preferences();
            }
        }
        // A preview never has a normal stored session or credential in UI
        // state. Local navigation must preserve its independent read status.
        if !self.demo_mode
            && self.active_transport == GoogleTransportKind::Rest
            && self.credential.is_none()
            && self.status != WorkspaceUiStatus::SigningIn
        {
            self.status = if self.configuration.is_some() {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
        }
    }

    #[cfg(target_vendor = "apple")]
    fn upgrade_allowed(&self) -> bool {
        !self.product_ui.startup_preferences_open()
            && self.transport_session.is_some()
            && self.sign_in_cancellation.is_none()
            && !self.mutation_in_flight
            && !self.mutation_recovery_in_progress
            && self.mutation_recovery_complete
            && self.status != WorkspaceUiStatus::VerificationRequired
    }

    #[cfg(target_vendor = "apple")]
    fn sync_native_updater(&mut self) {
        if let Some(updater) = &self.native_updater {
            let allowed = self.upgrade_allowed();
            let automatic = self.startup_preferences_storage.automatic_updates_enabled();
            updater.sync(automatic, allowed);
            let can_check = updater.can_check();
            self.product_ui.restore_updater_settings(
                automatic,
                true,
                can_check,
                format!("Версия {}", env!("CARGO_PKG_VERSION")),
                if can_check {
                    "Проверка через подписанный канал обновлений."
                } else {
                    "Проверка недоступна, пока идёт настройка, запись или проверка обновлений."
                },
            );
        }
    }

    fn sign_out_of_calendar(&mut self) {
        if self.demo_mode
            || self.active_transport != GoogleTransportKind::Rest
            || self.transport_session.is_none()
        {
            return;
        }
        if self.mutation_in_flight
            || self.mutation_recovery_in_progress
            || !self.mutation_recovery_complete
        {
            self.feedback =
                Some("Сначала дождитесь завершения записи или сверки. Вход не изменён.".to_owned());
            return;
        }
        if !crate::macos_preferences::stop_borrowing_swift_login()
            || self
                .secrets
                .write(crate::google_credentials::CREDENTIAL_ACCOUNT, None)
                .is_err()
        {
            self.feedback = Some("Не удалось выйти из аккаунта. Повторите попытку.".to_owned());
            return;
        }
        self.cancel_refresh();
        self.refresh_cancellation = None;
        self.generation = self.generation.wrapping_add(1);
        self.invalidate_automatic_notification_work();
        self.credential = None;
        self.identity = None;
        self.transport_session = None;
        self.product_ui.set_google_account_avatar(None);
        self.status = WorkspaceUiStatus::SetupRequired;
        self.snapshot = WorkspaceSnapshot::empty();
        self.event_move_preview = None;
        self.snapshot_store = Arc::new(MemorySnapshotStore::default());
        self.snapshot_persistence_available = false;
        self.selected_resource = None;
        self.product_ui.set_settings_open(false);
        self.product_ui
            .set_sign_in_available(self.configuration.is_some());
        self.product_ui
            .set_onboarding_status("Вы вышли из аккаунта Google в Календаре.");
    }

    fn start_sign_in(&mut self) {
        if self.demo_mode {
            return;
        }
        if self.active_transport != GoogleTransportKind::Rest {
            self.status = WorkspaceUiStatus::Failed;
            self.product_ui.set_onboarding_status(
                "Вход через Google OAuth доступен при прямом подключении REST.",
            );
            return;
        }
        if self.sign_in_cancellation.is_some() {
            return;
        }
        let Some(configuration) = self.configuration.clone() else {
            self.status = WorkspaceUiStatus::Failed;
            self.product_ui.set_onboarding_status(
                "Не удалось подготовить безопасную конфигурацию Google OAuth.",
            );
            return;
        };
        let cancellation = Arc::new(OperationCancellation::new());
        self.generation = self.generation.wrapping_add(1);
        self.sign_in_cancellation = Some(Arc::clone(&cancellation));
        self.status = WorkspaceUiStatus::SigningIn;
        let sender = self.sender.clone();
        let http = Arc::clone(&self.http);
        let generation = self.generation;
        thread::spawn(move || {
            let result = GoogleDesktopLogin::authorize_cancellable_with(
                &configuration,
                http.as_ref(),
                &SystemOAuthBrowser,
                &SystemOAuthLoopbackListenerFactory,
                Some(cancellation.as_ref()),
                LOGIN_CALLBACK_TIMEOUT,
            );
            let _ = sender.send(BackgroundMessage::SignIn {
                generation,
                configuration,
                result,
            });
        });
    }

    fn start_save_task(
        &mut self,
        identity: Option<TaskSelectionIdentity>,
        task_list_id: String,
        task: TaskFormData,
    ) {
        if self.mutation_in_flight {
            self.feedback = Some("Дождитесь завершения предыдущего изменения.".to_owned());
            return;
        }
        if self.mutation_recovery_in_progress {
            self.product_ui.task_save_finished(false);
            self.feedback = Some("Дождитесь завершения сверки перед новой записью.".to_owned());
            return;
        }
        if !self.mutation_recovery_complete {
            self.product_ui.task_save_finished(false);
            self.start_pending_recovery();
            return;
        }
        if !self
            .snapshot
            .task_lists
            .iter()
            .any(|list| list.id == task_list_id)
        {
            self.product_ui.task_save_finished(false);
            self.feedback = Some("Список задач больше не доступен. Обновите данные.".to_owned());
            return;
        }
        if let Some(identity) = &identity
            && (identity.task_list_id != task_list_id
                || !self
                    .snapshot
                    .tasks
                    .iter()
                    .any(|current| current.selection_identity() == *identity && !current.deleted))
        {
            self.product_ui.task_save_finished(false);
            self.feedback =
                Some("Задача больше не доступна для изменения. Обновите список.".to_owned());
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            self.product_ui.task_save_finished(false);
            self.status = if self.active_transport == GoogleTransportKind::Rest {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
            self.feedback = Some("Выбранное подключение Google недоступно.".to_owned());
            return;
        };
        let namespace = session.mutation_namespace.clone();
        let executor = Arc::clone(&session.executor);
        let journal = Arc::clone(&session.journal);
        self.cancel_refresh();
        let task_save = TaskSaveExpectation {
            identity: identity.clone(),
            task_list_id: task_list_id.clone(),
            title: task.title.trim().to_owned(),
            notes: task.notes.as_deref().unwrap_or("").to_owned(),
            due: task.due,
            local_reminder_at: task.local_reminder_at,
        };
        if let Some(identity) = identity.as_ref()
            && self
                .snapshot
                .tasks
                .iter()
                .find(|current| current.selection_identity() == *identity && !current.deleted)
                .is_some_and(|current| task_save_is_local_reminder_only(current, &task_save))
        {
            let task_identity = identity.clone();
            let local_reminder_at = task_save.local_reminder_at;
            self.cancel_refresh();
            self.generation = self.generation.wrapping_add(1);
            self.mutation_in_flight = true;
            self.task_reminder_generation = self.task_reminder_generation.wrapping_add(1);
            let generation = self.task_reminder_generation;
            let sender = self.sender.clone();
            let executor = Arc::clone(&executor);
            thread::spawn(move || {
                let result =
                    read_exact_task_resource(executor.as_ref(), &task_identity).map(Box::new);
                let _ = sender.send(BackgroundMessage::TaskReminderExactRead {
                    generation,
                    namespace,
                    expectation: task_save,
                    local_reminder_at,
                    result,
                });
            });
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let executor = Arc::clone(&executor);
        let journal = Arc::clone(&journal);
        let action = if identity.is_some() {
            MutationAction::TaskEdit
        } else {
            MutationAction::TaskCreation
        };
        self.mutation_in_flight = true;
        self.refresh_after_mutation = false;
        thread::spawn(move || {
            let result = save_task(
                executor.as_ref(),
                &namespace,
                journal.as_ref(),
                identity.as_ref(),
                &task_list_id,
                task,
            );
            let _ = sender.send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation,
                action,
                expectation: MutationExpectation::TaskSave(task_save),
                result,
            })));
        });
    }

    fn start_save_task_list(&mut self, identity: Option<String>, task_list: TaskListFormData) {
        if self.mutation_in_flight || self.mutation_recovery_in_progress {
            self.product_ui.task_list_save_finished(false, None);
            self.feedback = Some("Дождитесь завершения предыдущего изменения.".to_owned());
            return;
        }
        if !self.mutation_recovery_complete {
            self.product_ui.task_list_save_finished(false, None);
            self.start_pending_recovery();
            return;
        }
        if identity.as_ref().is_some_and(|identity| {
            !self
                .snapshot
                .task_lists
                .iter()
                .any(|list| list.id == *identity)
        }) {
            self.product_ui.task_list_save_finished(false, None);
            self.feedback =
                Some("Список больше не доступен для изменения. Обновите данные.".to_owned());
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            self.product_ui.task_list_save_finished(false, None);
            self.status = if self.active_transport == GoogleTransportKind::Rest {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
            self.feedback = Some("Выбранное подключение Google недоступно.".to_owned());
            return;
        };
        let namespace = session.mutation_namespace.clone();
        let executor = Arc::clone(&session.executor);
        let journal = Arc::clone(&session.journal);
        self.cancel_refresh();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let executor = Arc::clone(&executor);
        let journal = Arc::clone(&journal);
        let action = if identity.is_some() {
            MutationAction::TaskListEdit
        } else {
            MutationAction::TaskListCreation
        };
        let expectation = TaskListSaveExpectation {
            identity: identity.clone(),
            title: task_list.title.trim().to_owned(),
        };
        self.mutation_in_flight = true;
        self.refresh_after_mutation = false;
        thread::spawn(move || {
            let result = save_task_list(
                executor.as_ref(),
                &namespace,
                journal.as_ref(),
                identity.as_deref(),
                task_list,
            );
            let _ = sender.send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation,
                action,
                expectation: MutationExpectation::TaskListSave(expectation),
                result,
            })));
        });
    }

    fn start_delete_task_list(&mut self, identity: String) {
        if self.mutation_in_flight || self.mutation_recovery_in_progress {
            self.product_ui.task_list_delete_finished(false);
            self.feedback = Some("Дождитесь завершения предыдущего изменения.".to_owned());
            return;
        }
        if !self.mutation_recovery_complete {
            self.product_ui.task_list_delete_finished(false);
            self.start_pending_recovery();
            return;
        }
        if !self
            .snapshot
            .task_lists
            .iter()
            .any(|list| list.id == identity)
        {
            self.product_ui.task_list_delete_finished(false);
            self.feedback =
                Some("Список больше не доступен для удаления. Обновите данные.".to_owned());
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            self.product_ui.task_list_delete_finished(false);
            self.status = if self.active_transport == GoogleTransportKind::Rest {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
            self.feedback = Some("Выбранное подключение Google недоступно.".to_owned());
            return;
        };
        let namespace = session.mutation_namespace.clone();
        let executor = Arc::clone(&session.executor);
        let journal = Arc::clone(&session.journal);
        self.cancel_refresh();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let executor = Arc::clone(&executor);
        let journal = Arc::clone(&journal);
        self.mutation_in_flight = true;
        self.refresh_after_mutation = false;
        thread::spawn(move || {
            let result = delete_task_list_resource(
                executor.as_ref(),
                &namespace,
                journal.as_ref(),
                &identity,
            );
            let _ = sender.send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation,
                action: MutationAction::TaskListDeletion,
                expectation: MutationExpectation::TaskListDelete(identity),
                result,
            })));
        });
    }

    fn can_create_calendars(&self) -> bool {
        !self.demo_mode
            && self.transport_session.is_some()
            && (self.active_transport == GoogleTransportKind::Gws
                || self.credential.as_ref().is_some_and(|credential| {
                    credential
                        .granted_scopes
                        .iter()
                        .any(|scope| scope == crate::google_oauth::GOOGLE_CALENDAR_MANAGEMENT_SCOPE)
                }))
    }

    fn start_save_calendar(&mut self, draft: CalendarDraft) {
        if !self.can_create_calendars() {
            self.product_ui.calendar_creation_failed(
                "Создание календарей требует дополнительного доступа Google.",
            );
            return;
        }
        if self.mutation_in_flight || self.mutation_recovery_in_progress {
            self.product_ui
                .calendar_creation_failed("Дождитесь завершения предыдущего изменения.");
            return;
        }
        if !self.mutation_recovery_complete {
            self.product_ui
                .calendar_creation_failed("Сначала дождитесь сверки предыдущего изменения.");
            self.start_pending_recovery();
            return;
        }
        if draft.time_zone != self.time_zone.name() || draft.summary.trim().is_empty() {
            self.product_ui
                .calendar_creation_failed("Укажите название календаря и проверьте часовой пояс.");
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            self.product_ui
                .calendar_creation_failed("Подключение Google недоступно.");
            return;
        };
        self.cancel_refresh();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let repaint = self.egui_context.clone();
        let expectation = MutationExpectation::CalendarSave(CalendarDraft {
            summary: draft.summary.trim().to_owned(),
            time_zone: draft.time_zone.clone(),
        });
        self.mutation_in_flight = true;
        self.refresh_after_mutation = false;
        thread::spawn(move || {
            let result = GoogleMutationService::new(
                session.executor.as_ref(),
                &SystemRunnerClock,
                session.journal.as_ref(),
                &session.mutation_namespace,
            )
            .and_then(|service| service.create_calendar(draft, MutationAuthorization::UserSave));
            let _ = sender.send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation,
                action: MutationAction::CalendarCreation,
                expectation,
                result,
            })));
            repaint.request_repaint();
        });
    }

    fn start_save_event(
        &mut self,
        identity: Option<CalendarEventIdentity>,
        calendar_id: String,
        event: EventDraft,
        local_reminder_at: Option<DateTime<Utc>>,
    ) {
        if self.mutation_in_flight {
            self.feedback = Some("Дождитесь завершения предыдущего изменения.".to_owned());
            return;
        }
        if self.mutation_recovery_in_progress {
            self.product_ui.event_save_finished(false);
            self.feedback = Some("Дождитесь завершения сверки перед новой записью.".to_owned());
            return;
        }
        if !self.mutation_recovery_complete {
            self.product_ui.event_save_finished(false);
            self.start_pending_recovery();
            return;
        }
        if !self
            .snapshot
            .calendars
            .iter()
            .any(|calendar| calendar.id == calendar_id && calendar.is_writable())
        {
            self.product_ui.event_save_finished(false);
            self.feedback = Some(
                "Выберите доступный для записи календарь, затем повторите сохранение.".to_owned(),
            );
            return;
        }
        if identity.as_ref().is_some_and(|identity| {
            identity.calendar_id != calendar_id
                || !self.snapshot.events.iter().any(|current| {
                    current.identity() == *identity
                        && !current.recurring
                        && current.status.as_deref() != Some("cancelled")
                })
        }) {
            self.product_ui.event_save_finished(false);
            self.feedback =
                Some("Событие больше не доступно для изменения. Обновите календарь.".to_owned());
            return;
        }
        if local_reminder_at.is_some_and(|fire_date| fire_date <= Utc::now()) {
            self.product_ui.event_save_finished(false);
            self.feedback = Some("Укажите будущее время для локального напоминания.".to_owned());
            return;
        }
        if local_reminder_at.is_some()
            && (!matches!(&event.start, EventTimeDraft::Timed { .. })
                || !matches!(&event.end, EventTimeDraft::Timed { .. })
                || self.event_reminder_store.is_none())
        {
            self.product_ui.event_save_finished(false);
            self.feedback = Some(
                "Локальное напоминание доступно только для timed-событий в активном профиле Google."
                    .to_owned(),
            );
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            self.product_ui.event_save_finished(false);
            self.status = if self.active_transport == GoogleTransportKind::Rest {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
            self.feedback = Some("Выбранное подключение Google недоступно.".to_owned());
            return;
        };
        let namespace = session.mutation_namespace.clone();
        let executor = Arc::clone(&session.executor);
        let journal = Arc::clone(&session.journal);
        self.cancel_refresh();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let action = if identity.is_some() {
            MutationAction::EventEdit
        } else {
            MutationAction::EventCreation
        };
        let event_save = EventSaveExpectation {
            identity: identity.clone(),
            calendar_id: calendar_id.clone(),
            summary: event.summary.clone(),
            start: event.start.clone(),
            end: event.end.clone(),
            local_reminder_at,
        };
        if identity.is_some()
            && self
                .snapshot
                .events
                .iter()
                .find(|current| identity.as_ref() == Some(&current.identity()))
                .is_some_and(|current| event_matches_save_expectation(current, &event_save))
        {
            let Some(identity) = identity else {
                self.product_ui.event_save_finished(false);
                return;
            };
            self.event_reminder_generation = self.event_reminder_generation.wrapping_add(1);
            let generation = self.event_reminder_generation;
            let sender = self.sender.clone();
            let executor = Arc::clone(&executor);
            thread::spawn(move || {
                let result = read_exact_event_resource(executor.as_ref(), &identity).map(Box::new);
                let _ = sender.send(BackgroundMessage::EventReminderExactRead {
                    generation,
                    namespace,
                    expectation: event_save,
                    local_reminder_at,
                    result,
                });
            });
            return;
        }
        self.mutation_in_flight = true;
        self.refresh_after_mutation = false;
        let executor = Arc::clone(&executor);
        let journal = Arc::clone(&journal);
        thread::spawn(move || {
            let result = save_event(
                executor.as_ref(),
                &namespace,
                journal.as_ref(),
                identity.as_ref(),
                &calendar_id,
                event,
            );
            let _ = sender.send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation,
                action,
                expectation: MutationExpectation::EventSave(event_save),
                result,
            })));
        });
    }

    fn start_move_calendar_event(
        &mut self,
        identity: CalendarEventIdentity,
        start: EventTimeDraft,
        end: EventTimeDraft,
    ) {
        self.start_change_calendar_event_times(identity, start, end, None);
    }

    fn start_change_calendar_event_times(
        &mut self,
        identity: CalendarEventIdentity,
        start: EventTimeDraft,
        end: EventTimeDraft,
        resize: Option<CalendarResizeEdge>,
    ) {
        if self.demo_mode
            || self.mutation_in_flight
            || self.mutation_recovery_in_progress
            || self.event_move_preview.is_some()
            || self.status != WorkspaceUiStatus::Ready
        {
            return;
        }
        if !self.mutation_recovery_complete {
            self.start_pending_recovery();
            return;
        }
        let Some(event) = self.snapshot.events.iter().find(|event| {
            event.identity() == identity
                && !event.recurring
                && event.status.as_deref() != Some("cancelled")
        }) else {
            return;
        };
        if !self
            .snapshot
            .calendars
            .iter()
            .any(|calendar| calendar.id == identity.calendar_id && calendar.is_writable())
            || !(if let Some(edge) = resize {
                is_valid_calendar_resize(event, &start, &end, edge)
            } else {
                is_new_range_of_same_duration(event, &start, &end)
            })
        {
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            return;
        };
        let expected = EventMoveExpectation {
            identity,
            start,
            end,
        };
        self.event_move_preview = Some(EventMovePreview::new(
            expected.clone(),
            event,
            &self.snapshot,
        ));
        self.cancel_refresh();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let repaint = self.egui_context.clone();
        self.mutation_in_flight = true;
        self.refresh_after_mutation = false;
        self.egui_context.request_repaint();
        thread::spawn(move || {
            let patch = if let Some(edge) = resize {
                event_patch_for_resize(&expected.start, &expected.end, edge)
            } else {
                event_patch_for_move(&expected.start, &expected.end)
            };
            let result = GoogleMutationService::new(
                session.executor.as_ref(),
                &SystemRunnerClock,
                session.journal.as_ref(),
                &session.mutation_namespace,
            )
            .and_then(|service| {
                service.patch_event(&expected.identity, patch, MutationAuthorization::UserSave)
            });
            let _ = sender.send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation,
                action: MutationAction::EventMove,
                expectation: MutationExpectation::EventMove(expected),
                result,
            })));
            repaint.request_repaint();
        });
    }

    fn start_delete_event(&mut self, identity: CalendarEventIdentity) {
        if self.mutation_in_flight {
            self.product_ui.event_delete_finished(false);
            self.feedback = Some("Дождитесь завершения предыдущего изменения.".to_owned());
            return;
        }
        if self.mutation_recovery_in_progress {
            self.product_ui.event_delete_finished(false);
            self.feedback = Some("Дождитесь завершения сверки перед новой записью.".to_owned());
            return;
        }
        if !self.mutation_recovery_complete {
            self.product_ui.event_delete_finished(false);
            self.start_pending_recovery();
            return;
        }
        let event_available = self
            .snapshot
            .events
            .iter()
            .any(|event| event.identity() == identity && !event.recurring);
        let calendar_writable = self
            .snapshot
            .calendars
            .iter()
            .any(|calendar| calendar.id == identity.calendar_id && calendar.is_writable());
        if !event_available || !calendar_writable {
            self.product_ui.event_delete_finished(false);
            self.feedback =
                Some("Событие больше не доступно для удаления. Обновите календарь.".to_owned());
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            self.product_ui.event_delete_finished(false);
            self.status = if self.active_transport == GoogleTransportKind::Rest {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
            self.feedback = Some("Выбранное подключение Google недоступно.".to_owned());
            return;
        };
        let namespace = session.mutation_namespace.clone();
        let executor = Arc::clone(&session.executor);
        let journal = Arc::clone(&session.journal);
        self.cancel_refresh();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let executor = Arc::clone(&executor);
        let journal = Arc::clone(&journal);
        self.mutation_in_flight = true;
        self.refresh_after_mutation = false;
        thread::spawn(move || {
            let result =
                delete_event_resource(executor.as_ref(), &namespace, journal.as_ref(), &identity);
            let _ = sender.send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation,
                action: MutationAction::EventDeletion,
                expectation: MutationExpectation::EventDelete(identity),
                result,
            })));
        });
    }

    fn cancel_refresh(&mut self) {
        if let Some(cancellation) = &self.refresh_cancellation {
            cancellation.cancel();
        }
    }

    fn start_refresh(&mut self) {
        if self.demo_mode {
            return;
        }
        if self.mutation_in_flight {
            self.refresh_after_mutation = true;
            return;
        }
        if !self.mutation_recovery_complete {
            if !self.mutation_recovery_in_progress {
                self.start_pending_recovery();
            }
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            self.status = if self.active_transport == GoogleTransportKind::Rest {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
            return;
        };
        if session.kind != self.active_transport {
            self.status = WorkspaceUiStatus::Failed;
            self.feedback =
                Some("Подключение Google изменилось; перезапустите приложение.".to_owned());
            return;
        }
        self.cancel_refresh();
        let cancellation = Arc::new(OperationCancellation::new());
        self.generation = self.generation.wrapping_add(1);
        self.refresh_cancellation = Some(Arc::clone(&cancellation));
        self.status = WorkspaceUiStatus::Loading;
        let sender = self.sender.clone();
        let executor = Arc::clone(&session.executor);
        let store = Arc::clone(&self.snapshot_store);
        let storage_available = self.snapshot_persistence_available;
        let mut snapshot = self.snapshot.clone();
        let environment = self.environment();
        let mode = self.product_ui.calendar_mode();
        let range = CalendarDatePolicy::range_containing(
            self.product_ui.calendar_cursor(environment),
            mode,
            environment.time_zone,
            environment.first_weekday,
        );
        let Some(range) = range else {
            self.status = WorkspaceUiStatus::Failed;
            self.feedback = Some("Не удалось определить диапазон календаря.".to_owned());
            return;
        };
        let generation = self.generation;
        thread::spawn(move || {
            let result = refresh_snapshot(
                executor.as_ref(),
                &mut snapshot,
                &range,
                cancellation.as_ref(),
            );
            let persistence_failed = result
                .as_ref()
                .is_ok_and(|updated| !storage_available || store.commit(updated).is_err());
            let _ = sender.send(BackgroundMessage::Refresh {
                generation,
                result,
                persistence_failed,
            });
        });
    }

    fn reload_profile_snapshot(&mut self) {
        let (snapshot_store, persistence_available) =
            profile_snapshot_store_for_transport(self.active_transport, self.identity.as_deref());
        self.snapshot_store = snapshot_store;
        self.snapshot_persistence_available = persistence_available;
        if !persistence_available {
            self.feedback =
                Some("Локальный снимок не сохранится после закрытия приложения.".to_owned());
        }
        self.snapshot = self
            .snapshot_store
            .load()
            .unwrap_or_else(WorkspaceSnapshot::empty);
        self.task_metadata_store =
            profile_task_metadata_store(self.active_transport, self.identity.as_deref());
        self.event_reminder_store =
            profile_event_reminder_store(self.active_transport, self.identity.as_deref());
        self.event_reminder_generation = self.event_reminder_generation.wrapping_add(1);
        self.task_reminder_generation = self.task_reminder_generation.wrapping_add(1);
        self.sync_task_favorites(true);
        self.task_preferences_store = if self.active_transport == GoogleTransportKind::Gws {
            FileTaskPreferencesStore::application_gws_profile(&gws_profile_namespace()).ok()
        } else {
            FileTaskPreferencesStore::application_rest_profile(self.identity.as_deref()).ok()
        };
        let legacy_task_preferences = if self.active_transport == GoogleTransportKind::Gws {
            legacy_task_preferences(None)
        } else {
            legacy_task_preferences(self.identity.as_deref())
        };
        self.task_preferences = self
            .task_preferences_store
            .as_ref()
            .map(|store| {
                store.load_or_import_legacy_with_presentation(
                    legacy_task_preferences.as_deref(),
                    crate::macos_preferences::legacy_task_presentation(),
                )
            })
            .unwrap_or_default();
        self.product_ui
            .restore_task_preferences(self.task_preferences.clone());
        self.product_ui
            .restore_visible_calendar_ids(None, &self.snapshot);
        self.mutation_recovery_complete = false;
        self.mutation_recovery_in_progress = false;
        self.mutation_in_flight = false;
        self.refresh_after_mutation = false;
        self.pending_task_save_recovery = None;
        self.pending_task_completion_recovery = None;
        self.pending_task_delete_recovery = None;
        self.pending_completed_task_deletes_recovery = None;
        self.pending_task_ordering_recovery = None;
        self.pending_event_save_recovery = None;
        self.event_move_preview = None;
        self.pending_event_delete_recovery = None;
        self.pending_task_list_save_recovery = None;
        self.pending_task_list_delete_recovery = None;
        self.product_ui.completed_task_delete_finished();
        self.reload_automatic_notification_profile();
    }

    fn reload_automatic_notification_profile(&mut self) {
        self.notification_preferences_store = if self.active_transport == GoogleTransportKind::Gws {
            FileNotificationPreferencesStore::application_gws_profile(&gws_profile_namespace()).ok()
        } else {
            FileNotificationPreferencesStore::application_rest_profile(self.identity.as_deref())
                .ok()
        };
        let legacy_profile = if self.active_transport == GoogleTransportKind::Gws {
            None
        } else {
            self.identity.as_deref()
        };
        let legacy_preference = legacy_automatic_notifications_enabled(legacy_profile);
        self.notification_preferences = self
            .notification_preferences_store
            .as_ref()
            .map(|store| store.load_or_import_legacy(legacy_preference.or(Some(false))))
            .unwrap_or(NotificationPreferences {
                automatic_notifications_enabled: false,
            });
        let initial_status = if self.notification_preferences_store.is_some() {
            "Уведомления macOS ещё не проверены."
        } else {
            "Не удалось открыть настройки профиля уведомлений."
        };
        self.product_ui.restore_automatic_notification_preferences(
            self.notification_preferences
                .automatic_notifications_enabled,
            initial_status,
        );
        self.refresh_automatic_notifications_or_cleanup();
    }

    fn sync_task_favorites(&mut self, reset_before_loading: bool) {
        if reset_before_loading {
            self.product_ui.restore_favorite_task_ids(HashSet::new());
        }
        match read_profile_favorite_task_ids(
            self.identity.as_deref(),
            self.task_metadata_store
                .as_ref()
                .map(|store| store.as_ref() as &dyn LocalTaskMetadataStoring),
            &self.snapshot,
        ) {
            Ok(favorite_ids) => self.product_ui.restore_favorite_task_ids(favorite_ids),
            Err(_) => {
                self.feedback = Some("Не удалось загрузить локальное избранное задач.".to_owned());
            }
        }
    }

    fn start_pending_recovery(&mut self) {
        if self.mutation_recovery_in_progress || self.mutation_in_flight {
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            self.mutation_recovery_complete = false;
            self.status = if self.active_transport == GoogleTransportKind::Rest {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
            return;
        };
        self.cancel_refresh();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let executor = Arc::clone(&session.executor);
        let journal = Arc::clone(&session.journal);
        let mutation_namespace = session.mutation_namespace;
        let task_metadata_store = self.task_metadata_store.clone();
        self.mutation_recovery_in_progress = true;
        self.mutation_recovery_complete = false;
        self.status = WorkspaceUiStatus::Loading;
        thread::spawn(move || {
            let result = recover_pending_mutation(
                executor.as_ref(),
                &mutation_namespace,
                journal.as_ref(),
                task_metadata_store,
            );
            let (operation, result, recovered_move) = match result {
                Ok(recovery) => (
                    recovery.operation,
                    Ok(recovery.result),
                    recovery.verified_move.map(Box::new),
                ),
                Err(error) => (None, Err(error), None),
            };
            let _ = sender.send(BackgroundMessage::MutationRecovery {
                generation,
                operation,
                result,
                recovered_move,
            });
        });
    }

    fn start_delete_task(&mut self, identity: TaskSelectionIdentity) {
        if self.mutation_in_flight {
            self.product_ui.task_delete_finished(false);
            self.feedback = Some("Дождитесь завершения предыдущего изменения.".to_owned());
            return;
        }
        if self.mutation_recovery_in_progress {
            self.product_ui.task_delete_finished(false);
            self.feedback = Some("Дождитесь завершения сверки перед новой записью.".to_owned());
            return;
        }
        if !self.mutation_recovery_complete {
            self.product_ui.task_delete_finished(false);
            self.start_pending_recovery();
            return;
        }
        if !self
            .snapshot
            .tasks
            .iter()
            .any(|task| task.selection_identity() == identity && !task.deleted)
        {
            self.product_ui.task_delete_finished(false);
            self.feedback =
                Some("Задача больше не доступна для удаления. Обновите список.".to_owned());
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            self.product_ui.task_delete_finished(false);
            self.status = if self.active_transport == GoogleTransportKind::Rest {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
            self.feedback = Some("Выбранное подключение Google недоступно.".to_owned());
            return;
        };
        let namespace = session.mutation_namespace.clone();
        let executor = Arc::clone(&session.executor);
        let journal = Arc::clone(&session.journal);
        self.cancel_refresh();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let executor = Arc::clone(&executor);
        let journal = Arc::clone(&journal);
        self.mutation_in_flight = true;
        self.refresh_after_mutation = false;
        thread::spawn(move || {
            let result =
                delete_task_resource(executor.as_ref(), &namespace, journal.as_ref(), &identity);
            let _ = sender.send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation,
                action: MutationAction::TaskDeletion,
                expectation: MutationExpectation::TaskDelete(identity),
                result,
            })));
        });
    }

    fn start_delete_completed_tasks(&mut self, confirmed: Vec<TaskSelectionIdentity>) {
        if self.mutation_in_flight {
            self.product_ui.completed_task_delete_finished();
            self.feedback = Some("Дождитесь завершения предыдущего изменения.".to_owned());
            return;
        }
        if self.mutation_recovery_in_progress || !self.mutation_recovery_complete {
            self.product_ui.completed_task_delete_finished();
            self.feedback = Some("Дождитесь завершения сверки перед новой записью.".to_owned());
            self.start_pending_recovery();
            return;
        }

        let mut identities = HashSet::new();
        let mut requested = Vec::new();
        let mut tasks = Vec::new();
        let mut initial_skipped = 0;
        for identity in confirmed {
            if !identities.insert(identity.clone()) {
                initial_skipped += 1;
                continue;
            }
            requested.push(identity.clone());
            if let Some(task) = self.snapshot.tasks.iter().find(|task| {
                task.selection_identity() == identity && task.completed && !task.deleted
            }) {
                tasks.push(task.clone());
            } else {
                initial_skipped += 1;
            }
        }
        if tasks.is_empty() {
            self.product_ui.completed_task_delete_finished();
            self.feedback = Some(format!(
                "Нет доступных выполненных задач для удаления. Пропущено: {initial_skipped}."
            ));
            return;
        }

        let Some(session) = self.transport_session.clone() else {
            self.product_ui.completed_task_delete_finished();
            self.status = if self.active_transport == GoogleTransportKind::Rest {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
            self.feedback = Some("Выбранное подключение Google недоступно.".to_owned());
            return;
        };
        let namespace = session.mutation_namespace.clone();
        let executor = Arc::clone(&session.executor);
        let journal = Arc::clone(&session.journal);
        self.cancel_refresh();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let executor = Arc::clone(&executor);
        let journal = Arc::clone(&journal);
        self.mutation_in_flight = true;
        self.refresh_after_mutation = false;
        thread::spawn(move || {
            let result = delete_completed_tasks_resource(
                executor.as_ref(),
                &namespace,
                journal.as_ref(),
                &tasks,
            );
            let _ = sender.send(BackgroundMessage::CompletedTaskDeletion {
                generation,
                requested,
                initial_skipped,
                result,
            });
        });
    }

    fn start_set_task_completed(&mut self, identity: TaskSelectionIdentity, completed: bool) {
        if self.mutation_in_flight || self.mutation_recovery_in_progress {
            self.feedback =
                Some("Дождитесь завершения сверки или предыдущего изменения.".to_owned());
            return;
        }
        if !self.mutation_recovery_complete {
            self.start_pending_recovery();
            return;
        }
        if !self.snapshot.tasks.iter().any(|task| {
            task.task_list_id == identity.task_list_id
                && task.id == identity.task_id
                && !task.deleted
        }) {
            self.feedback =
                Some("Задача больше не доступна для изменения. Обновите список.".to_owned());
            return;
        }
        let Some(session) = self.transport_session.clone() else {
            self.status = if self.active_transport == GoogleTransportKind::Rest {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
            self.feedback = Some("Выбранное подключение Google недоступно.".to_owned());
            return;
        };
        let namespace = session.mutation_namespace.clone();
        let executor = Arc::clone(&session.executor);
        let journal = Arc::clone(&session.journal);
        self.cancel_refresh();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let executor = Arc::clone(&executor);
        let journal = Arc::clone(&journal);
        let expectation = TaskCompletionExpectation {
            identity: identity.clone(),
            completed,
        };
        self.mutation_in_flight = true;
        self.refresh_after_mutation = false;
        thread::spawn(move || {
            let result = set_task_completed(
                executor.as_ref(),
                &namespace,
                journal.as_ref(),
                &identity,
                completed,
            );
            let _ = sender.send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation,
                action: MutationAction::TaskCompletion,
                expectation: MutationExpectation::TaskCompletion(expectation),
                result,
            })));
        });
    }

    fn start_reorder_task(
        &mut self,
        identity: TaskSelectionIdentity,
        target: TaskSelectionIdentity,
        place_after: bool,
    ) {
        if self.mutation_in_flight || self.mutation_recovery_in_progress {
            self.feedback =
                Some("Дождитесь завершения сверки или предыдущего изменения.".to_owned());
            return;
        }
        if !self.mutation_recovery_complete {
            self.start_pending_recovery();
            return;
        }
        let Some(source_task) = self
            .snapshot
            .tasks
            .iter()
            .find(|task| task.selection_identity() == identity && !task.deleted)
            .cloned()
        else {
            self.feedback =
                Some("Задача больше не доступна для перемещения. Обновите список.".to_owned());
            return;
        };
        let Some(target_task) = self
            .snapshot
            .tasks
            .iter()
            .find(|task| task.selection_identity() == target && !task.deleted)
        else {
            self.feedback = Some("Целевая позиция больше не доступна. Обновите список.".to_owned());
            return;
        };
        let sort_mode = self.product_ui.task_sort();
        let Some(previous_sibling) = reorder_previous_sibling(
            &source_task,
            target_task,
            &self.snapshot.tasks,
            sort_mode,
            place_after,
        ) else {
            self.feedback = Some(
                "Задачу можно переставить только перед незавершённым соседом того же списка; в режиме «Дата» сроки должны совпадать."
                    .to_owned(),
            );
            return;
        };
        let expectation = TaskReorderExpectation {
            identity: identity.clone(),
            previous_sibling_id: previous_sibling.as_ref().map(|task| task.id.clone()),
        };
        let Some(session) = self.transport_session.clone() else {
            self.status = if self.active_transport == GoogleTransportKind::Rest {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
            self.feedback = Some("Выбранное подключение Google недоступно.".to_owned());
            return;
        };
        let namespace = session.mutation_namespace.clone();
        let executor = Arc::clone(&session.executor);
        let journal = Arc::clone(&session.journal);
        self.cancel_refresh();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let executor = Arc::clone(&executor);
        let journal = Arc::clone(&journal);
        self.mutation_in_flight = true;
        self.refresh_after_mutation = false;
        thread::spawn(move || {
            let result = reorder_task_resource(
                executor.as_ref(),
                &namespace,
                journal.as_ref(),
                &source_task,
                previous_sibling.as_ref(),
            );
            let _ = sender.send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation,
                action: MutationAction::TaskReorder,
                expectation: MutationExpectation::TaskReorder(expectation),
                result,
            })));
        });
    }

    fn start_move_task(
        &mut self,
        identity: TaskSelectionIdentity,
        destination_task_list_id: String,
    ) {
        if self.mutation_in_flight || self.mutation_recovery_in_progress {
            self.feedback =
                Some("Дождитесь завершения сверки или предыдущего изменения.".to_owned());
            return;
        }
        if !self.mutation_recovery_complete {
            self.start_pending_recovery();
            return;
        }
        if self.task_metadata_store.is_none() {
            self.feedback = Some(
                "Не удалось открыть локальное хранилище метаданных задач; перенос отменён."
                    .to_owned(),
            );
            return;
        }
        let Some(source_task) =
            task_move_source(&identity, &destination_task_list_id, &self.snapshot)
        else {
            self.feedback = Some(
                "Задача или целевой список больше не доступны для переноса. Обновите список."
                    .to_owned(),
            );
            return;
        };
        let Some(session) = self.transport_session.clone() else {
            self.status = if self.active_transport == GoogleTransportKind::Rest {
                WorkspaceUiStatus::SetupRequired
            } else {
                WorkspaceUiStatus::Failed
            };
            self.feedback = Some("Выбранное подключение Google недоступно.".to_owned());
            return;
        };
        let namespace = session.mutation_namespace.clone();
        let executor = Arc::clone(&session.executor);
        let journal = Arc::clone(&session.journal);
        let expectation = TaskMoveExpectation {
            source: identity,
            destination_task_list_id: destination_task_list_id.clone(),
            source_task: source_task.clone(),
        };
        self.cancel_refresh();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let sender = self.sender.clone();
        let executor = Arc::clone(&executor);
        let journal = Arc::clone(&journal);
        let task_metadata_store = self.task_metadata_store.clone();
        self.mutation_in_flight = true;
        self.refresh_after_mutation = false;
        thread::spawn(move || {
            let result = move_task_resource(
                executor.as_ref(),
                &namespace,
                journal.as_ref(),
                &source_task,
                &destination_task_list_id,
                task_metadata_store,
            );
            let _ = sender.send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation,
                action: MutationAction::TaskMove,
                expectation: MutationExpectation::TaskMove(expectation),
                result,
            })));
        });
    }

    fn persist_task_preferences(&mut self) {
        if self.demo_mode {
            self.task_preferences = self.product_ui.task_preferences().clone();
            return;
        }
        let Some(store) = &self.task_preferences_store else {
            self.feedback = Some("Не удалось определить хранилище настроек задач.".to_owned());
            return;
        };
        self.task_preferences = self.product_ui.task_preferences().clone();
        if store.save(&self.task_preferences).is_err() {
            self.feedback = Some("Не удалось сохранить настройки вида задач.".to_owned());
        }
    }

    fn open_task_editor(&mut self, identity: &TaskSelectionIdentity) {
        let Some(task) = self
            .snapshot
            .tasks
            .iter()
            .find(|task| !task.deleted && &task.selection_identity() == identity)
        else {
            return;
        };
        let reminder_at = self
            .identity
            .as_deref()
            .and_then(|namespace| LocalTaskMetadataIdentity::new(namespace, task.id.clone()).ok())
            .and_then(|identity| {
                self.task_metadata_store
                    .as_ref()?
                    .metadata(&identity)
                    .ok()?
                    .reminder_at
            });
        self.product_ui
            .edit_task_with_reminder(task, reminder_at, self.time_zone);
        self.selected_resource = None;
    }

    fn show_selected_resource(&mut self, context: &egui::Context) {
        let Some(selected) = self.selected_resource.clone() else {
            return;
        };
        match selected {
            SelectedResource::Event(identity) => {
                let event = self
                    .snapshot
                    .events
                    .iter()
                    .find(|event| {
                        event.calendar_id == identity.calendar_id && event.id == identity.event_id
                    })
                    .cloned();
                let calendar = self
                    .snapshot
                    .calendars
                    .iter()
                    .find(|calendar| calendar.id == identity.calendar_id)
                    .cloned();
                let calendar_title = calendar
                    .as_ref()
                    .map(|calendar| calendar.title.clone())
                    .unwrap_or_else(|| "Неизвестный календарь".to_owned());
                let can_write = !self.demo_mode
                    && calendar
                        .as_ref()
                        .is_some_and(|calendar| calendar.is_writable());
                let mut edit_requested = false;
                let mut close_requested = false;
                let dialog = ui_dialog::show(
                    context,
                    "event-details",
                    "Событие",
                    460.0,
                    |ui, layout| {
                        layout.body(ui, |ui| {
                            if let Some(event) = &event {
                                ui.heading(&event.title);
                                ui.label(format!("Календарь: {calendar_title}"));
                                ui.label(format!(
                                    "Начало: {}",
                                    event_time_text(&event.start, self.time_zone)
                                ));
                                ui.label(format!(
                                    "Окончание: {}",
                                    event_time_text(&event.end, self.time_zone)
                                ));
                                if let Some(location) = &event.location {
                                    ui.label(format!("Место: {location}"));
                                }
                                if event.recurring {
                                    ui.label(
                                        "Повторяющееся событие доступно только для просмотра.",
                                    );
                                } else if self.demo_mode {
                                    ui.label("В предпросмотре редактирование отключено.");
                                } else if !can_write {
                                    ui.label("Этот календарь доступен только для просмотра.");
                                }
                            } else {
                                ui.label("Событие больше не входит в загруженные данные.");
                            }
                        });
                        layout.footer(ui, |ui| {
                            let can_edit = can_write
                                && event.as_ref().is_some_and(|event| {
                                    !event.recurring && event.status.as_deref() != Some("cancelled")
                                });
                            (edit_requested, close_requested) = ui_dialog::action_row(
                                ui,
                                |ui| {
                                    can_edit
                                        && ui_dialog::primary_button(ui, "Изменить", true).clicked()
                                },
                                |ui| ui_dialog::button(ui, "Закрыть", true).clicked(),
                            );
                        });
                    },
                );
                if close_requested || dialog.should_close() {
                    self.selected_resource = None;
                }
                if edit_requested
                    && let (Some(event), Some(calendar)) = (event.as_ref(), calendar.as_ref())
                {
                    let reminder_at = self
                        .event_reminder_store
                        .as_ref()
                        .and_then(|store| store.record(&event.identity()).ok().flatten())
                        .map(|record| record.fire_date);
                    if self.product_ui.edit_event_with_reminder(
                        event,
                        calendar,
                        self.time_zone,
                        reminder_at,
                    ) {
                        self.selected_resource = None;
                    } else {
                        self.feedback =
                            Some("Это событие нельзя редактировать с текущими данными.".to_owned());
                    }
                }
            }
            SelectedResource::Task(identity) => {
                let task = self
                    .snapshot
                    .tasks
                    .iter()
                    .find(|task| {
                        task.task_list_id == identity.task_list_id && task.id == identity.task_id
                    })
                    .cloned();
                let list_title = self
                    .snapshot
                    .task_lists
                    .iter()
                    .find(|list| list.id == identity.task_list_id)
                    .map(|list| list.title.clone())
                    .unwrap_or_else(|| "Неизвестный список".to_owned());
                let mut close_requested = false;
                let mut edit_requested = false;
                let dialog = ui_dialog::show(
                    context,
                    "task-details",
                    "Задача",
                    460.0,
                    |ui, layout| {
                        layout.body(ui, |ui| {
                            if let Some(task) = &task {
                                ui.heading(&task.title);
                                ui.label(format!("Список: {list_title}"));
                                ui.label(match task.due {
                                    Some(due) => format!("Срок: {due}"),
                                    None => "Без срока".to_owned(),
                                });
                                ui.label(if task.completed {
                                    "Статус: выполнена"
                                } else {
                                    "Статус: в работе"
                                });
                                if let Some(notes) =
                                    task.notes.as_deref().filter(|notes| !notes.is_empty())
                                {
                                    ui.separator();
                                    ui.label(notes);
                                }
                            } else {
                                ui.label("Задача больше не входит в загруженные данные.");
                            }
                        });
                        layout.footer(ui, |ui| {
                            (edit_requested, close_requested) = ui_dialog::action_row(
                                ui,
                                |ui| {
                                    !self.demo_mode
                                        && task.is_some()
                                        && ui_dialog::primary_button(ui, "Изменить", true).clicked()
                                },
                                |ui| ui_dialog::button(ui, "Закрыть", true).clicked(),
                            );
                        });
                    },
                );
                if edit_requested && let Some(task) = task.as_ref() {
                    self.open_task_editor(&task.selection_identity());
                } else if close_requested || dialog.should_close() {
                    self.selected_resource = None;
                }
            }
        }
    }
}

fn event_time_text(value: &EventTime, fallback_time_zone: Tz) -> String {
    if let Some(date) = value.date_only {
        return date.to_string();
    }
    let Some(instant) = value.instant else {
        return "Время недоступно".to_owned();
    };
    let time_zone = value
        .time_zone_id
        .as_deref()
        .and_then(|identifier| identifier.parse::<Tz>().ok())
        .unwrap_or(fallback_time_zone);
    instant
        .with_timezone(&time_zone)
        .format("%Y-%m-%d %H:%M %Z")
        .to_string()
}

fn profile_snapshot_store_for_transport(
    transport: GoogleTransportKind,
    identity: Option<&str>,
) -> (Arc<dyn SnapshotStoring>, bool) {
    let result = if transport == GoogleTransportKind::Gws {
        FileSnapshotStore::application_default()
    } else {
        FileSnapshotStore::application_rest_profile(identity)
    };
    match result {
        Ok(store) => (Arc::new(store), true),
        Err(_) => (Arc::new(MemorySnapshotStore::default()), false),
    }
}

fn profile_event_reminder_store(
    transport: GoogleTransportKind,
    identity: Option<&str>,
) -> Option<Arc<dyn LocalEventReminderStoring>> {
    let namespace = identity?;
    let store = if transport == GoogleTransportKind::Gws {
        FileLocalEventReminderStore::application_gws_profile(namespace)
    } else {
        FileLocalEventReminderStore::application_rest_profile(namespace)
    };
    store
        .ok()
        .map(|store| Arc::new(store) as Arc<dyn LocalEventReminderStoring>)
}

fn profile_task_metadata_store(
    transport: GoogleTransportKind,
    identity: Option<&str>,
) -> Option<Arc<dyn LocalTaskMetadataStoring>> {
    let namespace = identity?;
    let store = if transport == GoogleTransportKind::Gws {
        FileLocalTaskMetadataStore::application_gws_profile(namespace)
    } else {
        FileLocalTaskMetadataStore::application_rest_profile(namespace)
    };
    store
        .ok()
        .map(|store| Arc::new(store) as Arc<dyn LocalTaskMetadataStoring>)
}

fn read_exact_event_resource(
    executor: &dyn GoogleRequestExecutor,
    identity: &CalendarEventIdentity,
) -> Result<CalendarEvent, GoogleReadError> {
    read_exact_event_with_executor(executor, identity)
}

fn read_exact_task_resource(
    executor: &dyn GoogleRequestExecutor,
    identity: &TaskSelectionIdentity,
) -> Result<GoogleTask, GoogleReadError> {
    read_exact_task_with_executor(executor, identity)
}

fn read_exact_task_with_executor(
    executor: &dyn GoogleRequestExecutor,
    identity: &TaskSelectionIdentity,
) -> Result<GoogleTask, GoogleReadError> {
    if identity.task_list_id.is_empty() || identity.task_id.is_empty() {
        return Err(GoogleReadError::InvalidInput("task_identity"));
    }
    let request = GoogleRequest::new(
        GoogleOperation::TaskGet,
        serde_json::json!({"tasklist":identity.task_list_id,"task":identity.task_id}),
        None,
    );
    let result = executor
        .execute(&request, Duration::from_secs(20), 2 * 1_024 * 1_024, None)
        .map_err(GoogleReadError::Runner)?;
    if result.exit_code != 0 {
        return Err(GoogleReadError::ApiFailure);
    }
    if result.stdout.len() > 2 * 1_024 * 1_024 {
        return Err(GoogleReadError::ResponseTooLarge);
    }
    let value: serde_json::Value = serde_json::from_slice(&result.stdout)
        .map_err(|_| GoogleReadError::InvalidResponse("json"))?;
    let task = GoogleTask::decode_api(&value, &identity.task_list_id)
        .map_err(|_| GoogleReadError::InvalidResponse("task"))?;
    if task.selection_identity() != *identity {
        return Err(GoogleReadError::InvalidResponse("task_identity"));
    }
    Ok(task)
}

fn read_local_task_reminders_exact(
    executor: &dyn GoogleRequestExecutor,
    tasks: &[GoogleTask],
) -> HashMap<TaskSelectionIdentity, TaskReminderObservation> {
    tasks
        .iter()
        .map(|task| {
            let identity = task.selection_identity();
            let observation = match read_exact_task_with_executor(executor, &identity) {
                Ok(task) => TaskReminderObservation::Present(Box::new(task)),
                Err(_) => TaskReminderObservation::Failed,
            };
            (identity, observation)
        })
        .collect()
}

fn scoped_task_reminder_identifier(
    profile_namespace: &str,
    task_id: &str,
) -> Result<String, NotificationError> {
    if profile_namespace == "gws" || profile_namespace == "demo" || task_id.is_empty() {
        return Err(NotificationError::InvalidRequest);
    }
    if profile_namespace.len() != 64
        || !profile_namespace
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(NotificationError::InvalidRequest);
    }
    let hash = digest(&SHA256, task_id.as_bytes());
    let mut suffix = String::with_capacity(32);
    for byte in hash.as_ref().iter().take(16) {
        use std::fmt::Write as _;
        let _ = write!(suffix, "{byte:02x}");
    }
    Ok(format!(
        "{REST_NOTIFICATION_PREFIX}{profile_namespace}.{TASK_NOTIFICATION_PREFIX}{suffix}"
    ))
}

#[cfg(test)]
fn task_reminder_request(
    profile_namespace: &str,
    task: &GoogleTask,
    fire_date: DateTime<Utc>,
) -> Result<NotificationRequest, NotificationError> {
    task_reminder_request_for_transport(
        profile_namespace,
        task,
        fire_date,
        GoogleTransportKind::Rest,
    )
}

fn task_reminder_request_for_transport(
    profile_namespace: &str,
    task: &GoogleTask,
    fire_date: DateTime<Utc>,
    transport: GoogleTransportKind,
) -> Result<NotificationRequest, NotificationError> {
    let identifier = scoped_task_reminder_identifier(profile_namespace, &task.id)?;
    let mut metadata = BTreeMap::new();
    metadata.insert("kind".to_owned(), "task-reminder".to_owned());
    metadata.insert("workspaceContext".to_owned(), profile_namespace.to_owned());
    metadata.insert(
        "transport".to_owned(),
        transport.as_user_defaults_value().to_owned(),
    );
    metadata.insert("resourceID".to_owned(), task.id.clone());
    metadata.insert("taskListID".to_owned(), task.task_list_id.clone());
    Ok(NotificationRequest {
        identifier,
        title: task.title.clone(),
        subtitle: Some(fire_date.to_rfc3339()),
        body: "Локальное напоминание".to_owned(),
        fire_date,
        metadata,
    })
}

fn read_exact_event_with_executor(
    executor: &dyn GoogleRequestExecutor,
    identity: &CalendarEventIdentity,
) -> Result<CalendarEvent, GoogleReadError> {
    if identity.calendar_id.is_empty() || identity.event_id.is_empty() {
        return Err(GoogleReadError::InvalidInput("event_identity"));
    }
    let request = GoogleRequest::new(
        GoogleOperation::EventGet,
        serde_json::json!({"calendarId":identity.calendar_id,"eventId":identity.event_id}),
        None,
    );
    let result = executor
        .execute(&request, Duration::from_secs(20), 2 * 1_024 * 1_024, None)
        .map_err(GoogleReadError::Runner)?;
    if result.exit_code != 0 {
        return Err(GoogleReadError::ApiFailure);
    }
    if result.stdout.len() > 2 * 1_024 * 1_024 {
        return Err(GoogleReadError::ResponseTooLarge);
    }
    let value: serde_json::Value = serde_json::from_slice(&result.stdout)
        .map_err(|_| GoogleReadError::InvalidResponse("json"))?;
    let event = CalendarEvent::decode_api(&value, &identity.calendar_id)
        .map_err(|_| GoogleReadError::InvalidResponse("event"))?;
    if event.identity() != *identity {
        return Err(GoogleReadError::InvalidResponse("event_identity"));
    }
    Ok(event)
}

fn read_local_event_reminders_exact(
    executor: &dyn GoogleRequestExecutor,
    records: &[LocalEventReminderRecord],
) -> EventReminderRead {
    let mut observations = HashMap::new();
    for record in records {
        let observation = match read_exact_event_with_executor(executor, &record.identity) {
            Ok(event) => EventReminderObservation::Present(Box::new(event)),
            Err(_) => EventReminderObservation::Failed,
        };
        observations.insert(record.identity.clone(), observation);
    }
    EventReminderRead {
        observations,
        authoritative: false,
    }
}

fn automatic_notification_read_range(
    now: chrono::DateTime<Utc>,
    time_zone: Tz,
) -> CalendarDateRange {
    CalendarDateRange {
        start: now - ChronoDuration::days(1),
        end_exclusive: now
            + ChronoDuration::days(30)
            + ChronoDuration::minutes(AUTOMATIC_NOTIFICATION_MAXIMUM_OFFSET_MINUTES)
            + ChronoDuration::seconds(1),
        time_zone,
    }
}

fn read_automatic_calendar_notifications(
    executor: &dyn GoogleRequestExecutor,
    range: &CalendarDateRange,
    cancellation: &dyn ReadCancellation,
) -> Result<AutomaticNotificationRead, GoogleReadError> {
    let clock = SystemRunnerClock;
    let reader = GoogleReadService::new(executor, &clock);
    let calendars = reader.calendars(Some(cancellation))?;
    let next_index = AtomicUsize::new(0);
    type CalendarEventReadResult = Result<Vec<CalendarEvent>, GoogleReadError>;
    type CalendarEventReadResults = Mutex<Vec<Option<CalendarEventReadResult>>>;
    let outcomes: CalendarEventReadResults =
        Mutex::new((0..calendars.len()).map(|_| None).collect());

    thread::scope(|scope| {
        for _ in 0..calendars.len().min(MAX_PARALLEL_READS) {
            let reader = &reader;
            let calendars = &calendars;
            let next_index = &next_index;
            let outcomes = &outcomes;
            scope.spawn(move || {
                loop {
                    if cancellation.check().is_err() {
                        break;
                    }
                    let index = next_index.fetch_add(1, Ordering::Relaxed);
                    let Some(calendar) = calendars.get(index) else {
                        break;
                    };
                    let result = reader.events(&calendar.id, range, Some(cancellation));
                    outcomes
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)[index] = Some(result);
                }
            });
        }
    });
    cancellation
        .check()
        .map_err(|_| GoogleReadError::Cancelled)?;

    let outcomes = outcomes
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut events_by_calendar = BTreeMap::new();
    let mut failed_calendar_ids = BTreeSet::new();
    for (calendar, outcome) in calendars.iter().zip(outcomes) {
        match outcome {
            Some(Ok(events)) => {
                events_by_calendar.insert(calendar.id.clone(), events);
            }
            Some(Err(_)) | None => {
                failed_calendar_ids.insert(calendar.id.clone());
            }
        }
    }
    Ok(AutomaticNotificationRead {
        calendars,
        events_by_calendar,
        failed_calendar_ids,
    })
}

fn read_profile_favorite_task_ids(
    profile_namespace: Option<&str>,
    store: Option<&dyn LocalTaskMetadataStoring>,
    snapshot: &WorkspaceSnapshot,
) -> Result<HashSet<String>, LocalTaskMetadataError> {
    let Some(profile_namespace) = profile_namespace else {
        return Ok(HashSet::new());
    };
    let Some(store) = store else {
        return Err(LocalTaskMetadataError);
    };

    let mut favorite_ids = HashSet::new();
    for task in snapshot.tasks.iter().filter(|task| !task.deleted) {
        let identity =
            LocalTaskMetadataIdentity::new(profile_namespace.to_owned(), task.id.clone())?;
        if store.metadata(&identity)?.favorite {
            favorite_ids.insert(task.id.clone());
        }
    }
    Ok(favorite_ids)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FavoriteUpdateError {
    ProfileUnavailable,
    TaskUnavailable,
    MetadataStore,
}

fn update_task_favorite(
    product_ui: &mut ProductUiState,
    snapshot: &WorkspaceSnapshot,
    profile_namespace: Option<&str>,
    store: Option<&dyn LocalTaskMetadataStoring>,
    selection: &TaskSelectionIdentity,
    favorite: bool,
) -> Result<(), FavoriteUpdateError> {
    let profile_namespace = profile_namespace.ok_or(FavoriteUpdateError::ProfileUnavailable)?;
    let store = store.ok_or(FavoriteUpdateError::MetadataStore)?;
    if !snapshot.tasks.iter().any(|task| {
        !task.deleted && task.task_list_id == selection.task_list_id && task.id == selection.task_id
    }) {
        return Err(FavoriteUpdateError::TaskUnavailable);
    }

    let metadata_identity =
        LocalTaskMetadataIdentity::new(profile_namespace.to_owned(), selection.task_id.clone())
            .map_err(|_| FavoriteUpdateError::MetadataStore)?;
    let mut metadata = store
        .metadata(&metadata_identity)
        .map_err(|_| FavoriteUpdateError::MetadataStore)?;
    metadata.favorite = favorite;
    store
        .set(&metadata_identity, metadata)
        .map_err(|_| FavoriteUpdateError::MetadataStore)?;

    product_ui.set_task_favorite(&selection.task_id, favorite);
    Ok(())
}

fn recover_pending_mutation(
    executor: &dyn GoogleRequestExecutor,
    namespace: &str,
    journal: &FileMutationJournalStore,
    task_metadata_store: Option<Arc<dyn LocalTaskMetadataStoring>>,
) -> Result<PendingMutationRecovery, GoogleMutationError> {
    let clock = SystemRunnerClock;
    let recovered_move = Arc::new(Mutex::new(None));
    let hook = LocalVerifiedTaskMoveHook {
        namespace: namespace.to_owned(),
        task_metadata_store,
        recovered_move: Arc::clone(&recovered_move),
    };
    let service = GoogleMutationService::new(executor, &clock, journal, namespace)?
        .with_verified_task_move_hook(&hook);
    if let Some(status) = service.pending_status()? {
        let result = service.recheck_pending()?;
        let move_context = recovered_move
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        Ok(PendingMutationRecovery {
            operation: Some(status.operation),
            result: Some(result),
            verified_move: move_context,
        })
    } else {
        Ok(PendingMutationRecovery {
            operation: None,
            result: None,
            verified_move: None,
        })
    }
}

fn set_task_completed(
    executor: &dyn GoogleRequestExecutor,
    namespace: &str,
    journal: &FileMutationJournalStore,
    identity: &TaskSelectionIdentity,
    completed: bool,
) -> Result<GoogleMutationResult, GoogleMutationError> {
    let clock = SystemRunnerClock;
    let service = GoogleMutationService::new(executor, &clock, journal, namespace)?;
    service.set_task_completed(
        identity,
        completed,
        MutationAuthorization::UserCompletionToggle,
    )
}

fn reorder_task_resource(
    executor: &dyn GoogleRequestExecutor,
    namespace: &str,
    journal: &FileMutationJournalStore,
    task: &GoogleTask,
    previous_sibling: Option<&GoogleTask>,
) -> Result<GoogleMutationResult, GoogleMutationError> {
    let clock = SystemRunnerClock;
    let service = GoogleMutationService::new(executor, &clock, journal, namespace)?;
    service.reorder_task(task, previous_sibling, MutationAuthorization::UserSave)
}

fn move_task_resource(
    executor: &dyn GoogleRequestExecutor,
    namespace: &str,
    journal: &FileMutationJournalStore,
    task: &GoogleTask,
    destination_task_list_id: &str,
    task_metadata_store: Option<Arc<dyn LocalTaskMetadataStoring>>,
) -> Result<GoogleMutationResult, GoogleMutationError> {
    let clock = SystemRunnerClock;
    let recovered_move = Arc::new(Mutex::new(None));
    let hook = LocalVerifiedTaskMoveHook {
        namespace: namespace.to_owned(),
        task_metadata_store,
        recovered_move,
    };
    let service = GoogleMutationService::new(executor, &clock, journal, namespace)?
        .with_verified_task_move_hook(&hook);
    service.move_task(
        task,
        destination_task_list_id,
        MutationAuthorization::UserSave,
    )
}

fn save_task(
    executor: &dyn GoogleRequestExecutor,
    namespace: &str,
    journal: &FileMutationJournalStore,
    identity: Option<&TaskSelectionIdentity>,
    task_list_id: &str,
    task: TaskFormData,
) -> Result<GoogleMutationResult, GoogleMutationError> {
    let clock = SystemRunnerClock;
    let service = GoogleMutationService::new(executor, &clock, journal, namespace)?;
    match identity {
        Some(identity) => service.patch_task(
            identity,
            task_patch_from_form(task),
            MutationAuthorization::UserSave,
        ),
        None => service.create_task(
            task_list_id,
            TaskDraft {
                title: task.title,
                notes: task.notes,
                due: task.due,
            },
            MutationAuthorization::UserSave,
        ),
    }
}

fn save_task_list(
    executor: &dyn GoogleRequestExecutor,
    namespace: &str,
    journal: &FileMutationJournalStore,
    identity: Option<&str>,
    task_list: TaskListFormData,
) -> Result<GoogleMutationResult, GoogleMutationError> {
    let clock = SystemRunnerClock;
    let service = GoogleMutationService::new(executor, &clock, journal, namespace)?;
    let draft = TaskListDraft {
        title: task_list.title,
    };
    match identity {
        Some(identity) => service.patch_task_list(identity, draft, MutationAuthorization::UserSave),
        None => service.create_task_list(draft, MutationAuthorization::UserSave),
    }
}

fn delete_task_list_resource(
    executor: &dyn GoogleRequestExecutor,
    namespace: &str,
    journal: &FileMutationJournalStore,
    identity: &str,
) -> Result<GoogleMutationResult, GoogleMutationError> {
    let clock = SystemRunnerClock;
    let service = GoogleMutationService::new(executor, &clock, journal, namespace)?;
    service.delete_task_list(identity, MutationAuthorization::ConfirmedDelete)
}

fn task_patch_from_form(task: TaskFormData) -> TaskPatch {
    TaskPatch {
        title: Some(task.title),
        notes: Some(task.notes.unwrap_or_default()),
        due: task
            .due
            .map(MutationDraftValue::Set)
            .unwrap_or(MutationDraftValue::Clear),
    }
}

fn delete_task_resource(
    executor: &dyn GoogleRequestExecutor,
    namespace: &str,
    journal: &FileMutationJournalStore,
    identity: &TaskSelectionIdentity,
) -> Result<GoogleMutationResult, GoogleMutationError> {
    let clock = SystemRunnerClock;
    let service = GoogleMutationService::new(executor, &clock, journal, namespace)?;
    service.delete_task(identity, MutationAuthorization::ConfirmedDelete)
}

fn delete_completed_tasks_resource(
    executor: &dyn GoogleRequestExecutor,
    namespace: &str,
    journal: &FileMutationJournalStore,
    tasks: &[GoogleTask],
) -> Result<CompletedTaskDeletionOutcome, GoogleMutationError> {
    let clock = SystemRunnerClock;
    let service = GoogleMutationService::new(executor, &clock, journal, namespace)?;
    service.delete_completed_tasks(tasks, MutationAuthorization::ConfirmedDelete)
}

fn save_event(
    executor: &dyn GoogleRequestExecutor,
    namespace: &str,
    journal: &FileMutationJournalStore,
    identity: Option<&CalendarEventIdentity>,
    calendar_id: &str,
    event: EventDraft,
) -> Result<GoogleMutationResult, GoogleMutationError> {
    let clock = SystemRunnerClock;
    let service = GoogleMutationService::new(executor, &clock, journal, namespace)?;
    match identity {
        Some(identity) => service.patch_event(
            identity,
            event_patch_from_form(event),
            MutationAuthorization::UserSave,
        ),
        None => service.create_event(calendar_id, event, MutationAuthorization::UserSave),
    }
}

fn event_patch_for_move(start: &EventTimeDraft, end: &EventTimeDraft) -> EventPatch {
    EventPatch {
        start: Some(start.clone()),
        end: Some(end.clone()),
        ..EventPatch::default()
    }
}

fn event_patch_for_resize(
    start: &EventTimeDraft,
    end: &EventTimeDraft,
    edge: CalendarResizeEdge,
) -> EventPatch {
    EventPatch {
        start: (edge == CalendarResizeEdge::Start).then(|| start.clone()),
        end: (edge == CalendarResizeEdge::End).then(|| end.clone()),
        ..EventPatch::default()
    }
}

fn optimistic_event_time(draft: &EventTimeDraft) -> EventTime {
    match draft {
        EventTimeDraft::AllDay(date) => EventTime {
            raw_value: date.to_string(),
            instant: None,
            date_only: Some(*date),
            time_zone_id: None,
        },
        EventTimeDraft::Timed { instant, time_zone } => EventTime {
            raw_value: instant.to_rfc3339(),
            instant: Some(*instant),
            date_only: None,
            time_zone_id: time_zone.clone(),
        },
    }
}

fn event_patch_from_form(event: EventDraft) -> EventPatch {
    EventPatch {
        summary: Some(event.summary),
        start: Some(event.start),
        end: Some(event.end),
        ..EventPatch::default()
    }
}

fn delete_event_resource(
    executor: &dyn GoogleRequestExecutor,
    namespace: &str,
    journal: &FileMutationJournalStore,
    identity: &CalendarEventIdentity,
) -> Result<GoogleMutationResult, GoogleMutationError> {
    let clock = SystemRunnerClock;
    let service = GoogleMutationService::new(executor, &clock, journal, namespace)?;
    service.delete_event(identity, MutationAuthorization::ConfirmedDelete)
}

fn apply_verified_result(
    result: &GoogleMutationResult,
    snapshot: &WorkspaceSnapshot,
) -> Option<WorkspaceSnapshot> {
    if let GoogleMutationResult::CompletedTasksDeleted(identities) = result {
        return Some(snapshot_reducer::apply_completed_task_deletes(
            identities, snapshot,
        ));
    }
    let mutation = match result {
        GoogleMutationResult::CalendarVerified(calendar) => {
            VerifiedMutation::CalendarUpsert(calendar.clone())
        }
        GoogleMutationResult::EventVerified(event) => VerifiedMutation::EventUpsert(event.clone()),
        GoogleMutationResult::TaskListVerified(list) => {
            VerifiedMutation::TaskListUpsert(list.clone())
        }
        GoogleMutationResult::TaskVerified(task) => VerifiedMutation::TaskUpsert(task.clone()),
        GoogleMutationResult::CompletedTasksDeleted(_) => unreachable!("handled above"),
        GoogleMutationResult::ResourceDeleted => return None,
    };
    Some(snapshot_reducer::apply(&mutation, snapshot))
}

fn reorder_previous_sibling(
    source: &GoogleTask,
    target: &GoogleTask,
    tasks: &[GoogleTask],
    sort_mode: TaskSortMode,
    place_after: bool,
) -> Option<Option<GoogleTask>> {
    if source.selection_identity() == target.selection_identity()
        || source.task_list_id != target.task_list_id
        || source.parent != target.parent
        || source.completed
        || target.completed
        || source.deleted
        || target.deleted
        || !sort_mode.allows_due_pair(source.due, target.due)
        || !tasks
            .iter()
            .any(|task| task.selection_identity() == source.selection_identity() && !task.deleted)
        || !tasks
            .iter()
            .any(|task| task.selection_identity() == target.selection_identity() && !task.deleted)
    {
        return None;
    }

    let remaining_siblings: Vec<_> = TaskOrdering::siblings(source, tasks)
        .into_iter()
        .filter(|task| task.id != source.id)
        .collect();
    let target_index = remaining_siblings
        .iter()
        .position(|task| task.selection_identity() == target.selection_identity())?;
    if place_after {
        // Google Tasks move(previous=target) inserts the task directly after
        // its intended sibling, without patching any date or content fields.
        Some(Some(remaining_siblings[target_index].clone()))
    } else if target_index == 0 {
        Some(None)
    } else {
        Some(Some(remaining_siblings[target_index - 1].clone()))
    }
}

fn task_move_source(
    identity: &TaskSelectionIdentity,
    destination_task_list_id: &str,
    snapshot: &WorkspaceSnapshot,
) -> Option<GoogleTask> {
    if identity.task_list_id == destination_task_list_id
        || !snapshot
            .task_lists
            .iter()
            .any(|list| list.id == destination_task_list_id)
        || snapshot.tasks.iter().any(|task| {
            task.task_list_id == destination_task_list_id
                && task.id == identity.task_id
                && !task.deleted
        })
    {
        return None;
    }
    snapshot
        .tasks
        .iter()
        .find(|task| task.selection_identity() == *identity && !task.deleted)
        .cloned()
}

fn task_matches_move_expectation(task: &GoogleTask, expected: &TaskMoveExpectation) -> bool {
    !task.id.trim().is_empty()
        && task.task_list_id == expected.destination_task_list_id
        && expected.source.task_list_id == expected.source_task.task_list_id
        && expected.source.task_id == expected.source_task.id
        && task.task_list_id != expected.source.task_list_id
        && task.title == expected.source_task.title
        && task.notes == expected.source_task.notes
        && task.due == expected.source_task.due
        && task.completed == expected.source_task.completed
        && !task.deleted
}

fn task_move_expectation_from_verified_context(
    context: &VerifiedTaskMove,
    snapshot: &WorkspaceSnapshot,
) -> Option<TaskMoveExpectation> {
    let source_task = snapshot
        .tasks
        .iter()
        .find(|task| task.selection_identity() == context.source && !task.deleted)?
        .clone();
    let expected = TaskMoveExpectation {
        source: context.source.clone(),
        destination_task_list_id: context.destination.task_list_id.clone(),
        source_task,
    };
    if task_matches_move_expectation(&context.destination, &expected)
        && !snapshot.tasks.iter().any(|task| {
            !task.deleted
                && task.selection_identity() == context.destination.selection_identity()
                && task.selection_identity() != context.source
        })
    {
        Some(expected)
    } else {
        None
    }
}

fn prepare_task_move_metadata(
    profile_namespace: Option<&str>,
    store: Option<&dyn LocalTaskMetadataStoring>,
    source: &TaskSelectionIdentity,
    destination: &GoogleTask,
) -> Result<(), LocalTaskMetadataError> {
    let Some(profile_namespace) = profile_namespace else {
        return Err(LocalTaskMetadataError);
    };
    let Some(store) = store else {
        return Err(LocalTaskMetadataError);
    };
    let source_metadata =
        LocalTaskMetadataIdentity::new(profile_namespace.to_owned(), source.task_id.clone())?;
    let destination_metadata =
        LocalTaskMetadataIdentity::new(profile_namespace.to_owned(), destination.id.clone())?;
    store.prepare_migration(&source_metadata, &destination_metadata)
}

fn prepare_verified_task_move_metadata(
    profile_namespace: Option<&str>,
    store: Option<&dyn LocalTaskMetadataStoring>,
    source: &TaskSelectionIdentity,
    destination: &GoogleTask,
) -> Result<(), LocalTaskMetadataError> {
    prepare_task_move_metadata(profile_namespace, store, source, destination)?;
    if source.task_id == destination.id {
        return Ok(());
    }
    let profile_namespace = profile_namespace.ok_or(LocalTaskMetadataError)?;
    let source_metadata =
        LocalTaskMetadataIdentity::new(profile_namespace.to_owned(), source.task_id.clone())?;
    let destination_metadata =
        LocalTaskMetadataIdentity::new(profile_namespace.to_owned(), destination.id.clone())?;
    let migration = LocalTaskMetadataMigration::new(source_metadata, destination_metadata)?;
    store
        .ok_or(LocalTaskMetadataError)?
        .record_verified_migration(&migration)
}

struct LocalVerifiedTaskMoveHook {
    namespace: String,
    task_metadata_store: Option<Arc<dyn LocalTaskMetadataStoring>>,
    recovered_move: Arc<Mutex<Option<VerifiedTaskMove>>>,
}

impl VerifiedTaskMoveHook for LocalVerifiedTaskMoveHook {
    fn prepare_verified_move(
        &self,
        source: &TaskSelectionIdentity,
        destination: &GoogleTask,
    ) -> Result<(), VerifiedTaskMoveHookError> {
        prepare_verified_task_move_metadata(
            Some(&self.namespace),
            self.task_metadata_store
                .as_ref()
                .map(|store| store.as_ref() as &dyn LocalTaskMetadataStoring),
            source,
            destination,
        )
        .map_err(|_| VerifiedTaskMoveHookError)?;
        *self
            .recovered_move
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(VerifiedTaskMove {
            source: source.clone(),
            destination: destination.clone(),
        });
        Ok(())
    }
}

struct TaskOrderingRecoveryOutcome {
    snapshot: WorkspaceSnapshot,
    move_source: Option<TaskSelectionIdentity>,
}

fn recover_task_ordering_result(
    operation: Option<GoogleOperation>,
    pending: Option<(MutationAction, MutationExpectation)>,
    result: Option<&GoogleMutationResult>,
    snapshot: &WorkspaceSnapshot,
) -> Option<TaskOrderingRecoveryOutcome> {
    let result = result?;
    if let Some((action, expectation)) = pending {
        let operation_matches = matches!(
            (action, operation),
            (MutationAction::TaskMove, Some(GoogleOperation::TaskMove))
                | (
                    MutationAction::TaskReorder,
                    Some(GoogleOperation::TaskReorder)
                )
        );
        if !operation_matches {
            return None;
        }
        let updated = apply_user_mutation_result(action, result, &expectation, snapshot)?;
        let move_source = match &expectation {
            MutationExpectation::TaskMove(expected) => Some(expected.source.clone()),
            _ => None,
        };
        return Some(TaskOrderingRecoveryOutcome {
            snapshot: updated,
            move_source,
        });
    }

    match (operation?, result) {
        (GoogleOperation::TaskMove, GoogleMutationResult::TaskVerified(task)) => {
            let destination_identity = task.selection_identity();
            let matching_sources: Vec<_> = snapshot
                .tasks
                .iter()
                .filter(|source| {
                    !source.deleted
                        && source.id == task.id
                        && source.task_list_id != task.task_list_id
                        && source.title == task.title
                        && source.notes == task.notes
                        && source.due == task.due
                        && source.completed == task.completed
                })
                .map(GoogleTask::selection_identity)
                .collect();
            if matching_sources.len() == 1 {
                let source = matching_sources.into_iter().next()?;
                Some(TaskOrderingRecoveryOutcome {
                    snapshot: snapshot_reducer::apply(
                        &VerifiedMutation::TaskMove {
                            source: source.clone(),
                            task: task.clone(),
                        },
                        snapshot,
                    ),
                    move_source: Some(source),
                })
            } else if matching_sources.is_empty()
                && snapshot
                    .tasks
                    .iter()
                    .any(|current| current.selection_identity() == destination_identity)
            {
                Some(TaskOrderingRecoveryOutcome {
                    snapshot: snapshot_reducer::apply(
                        &VerifiedMutation::TaskUpsert(task.clone()),
                        snapshot,
                    ),
                    move_source: None,
                })
            } else {
                None
            }
        }
        (GoogleOperation::TaskReorder, GoogleMutationResult::TaskVerified(task)) => {
            let identity = task.selection_identity();
            if task.deleted
                || !snapshot
                    .tasks
                    .iter()
                    .any(|current| current.selection_identity() == identity && !current.deleted)
            {
                return None;
            }
            Some(TaskOrderingRecoveryOutcome {
                snapshot: snapshot_reducer::apply(
                    &VerifiedMutation::TaskUpsert(task.clone()),
                    snapshot,
                ),
                move_source: None,
            })
        }
        _ => None,
    }
}

fn same_task_identity_set(
    expected: &[TaskSelectionIdentity],
    actual: &[TaskSelectionIdentity],
) -> bool {
    expected.len() == actual.len()
        && expected.iter().cloned().collect::<HashSet<_>>()
            == actual.iter().cloned().collect::<HashSet<_>>()
}

fn apply_user_mutation_result(
    action: MutationAction,
    result: &GoogleMutationResult,
    expectation: &MutationExpectation,
    snapshot: &WorkspaceSnapshot,
) -> Option<WorkspaceSnapshot> {
    let mutation = match (action, result, expectation) {
        (
            MutationAction::CalendarCreation,
            GoogleMutationResult::CalendarVerified(calendar),
            MutationExpectation::CalendarSave(expected),
        ) if calendar.title == expected.summary
            && calendar.access_role == "owner"
            && calendar.time_zone_id.as_deref() == Some(expected.time_zone.as_str()) =>
        {
            VerifiedMutation::CalendarUpsert(calendar.clone())
        }
        (
            MutationAction::TaskCreation | MutationAction::TaskEdit,
            GoogleMutationResult::TaskVerified(task),
            MutationExpectation::TaskSave(expected),
        ) if task_matches_save_expectation(task, expected) => {
            VerifiedMutation::TaskUpsert(task.clone())
        }
        (
            MutationAction::TaskCompletion,
            GoogleMutationResult::TaskVerified(task),
            MutationExpectation::TaskCompletion(expected),
        ) if task.selection_identity() == expected.identity
            && task.completed == expected.completed
            && !task.deleted =>
        {
            VerifiedMutation::TaskUpsert(task.clone())
        }
        (
            MutationAction::TaskReorder,
            GoogleMutationResult::TaskVerified(task),
            MutationExpectation::TaskReorder(expected),
        ) if task.selection_identity() == expected.identity
            && !task.completed
            && !task.deleted
            && expected
                .previous_sibling_id
                .as_deref()
                .is_none_or(|previous_id| {
                    snapshot.tasks.iter().any(|previous| {
                        previous.task_list_id == expected.identity.task_list_id
                            && previous.id == previous_id
                            && previous.parent == task.parent
                            && !previous.completed
                            && !previous.deleted
                            && previous.id != task.id
                    })
                }) =>
        {
            VerifiedMutation::TaskUpsert(task.clone())
        }
        (
            MutationAction::TaskMove,
            GoogleMutationResult::TaskVerified(task),
            MutationExpectation::TaskMove(expected),
        ) if task_matches_move_expectation(task, expected)
            && !snapshot.tasks.iter().any(|current| {
                !current.deleted && current.selection_identity() == task.selection_identity()
            }) =>
        {
            VerifiedMutation::TaskMove {
                source: expected.source.clone(),
                task: task.clone(),
            }
        }
        (
            MutationAction::TaskDeletion,
            GoogleMutationResult::ResourceDeleted,
            MutationExpectation::TaskDelete(identity),
        ) => VerifiedMutation::TaskDelete(identity.clone()),
        (
            MutationAction::EventCreation | MutationAction::EventEdit,
            GoogleMutationResult::EventVerified(event),
            MutationExpectation::EventSave(expected),
        ) if event_matches_save_expectation(event, expected) => {
            VerifiedMutation::EventUpsert(event.clone())
        }
        (
            MutationAction::EventMove,
            GoogleMutationResult::EventVerified(event),
            MutationExpectation::EventMove(expected),
        ) if event.identity() == expected.identity
            && !event.recurring
            && event.status.as_deref() != Some("cancelled")
            && event_time_matches(&event.start, &expected.start)
            && event_time_matches(&event.end, &expected.end) =>
        {
            VerifiedMutation::EventUpsert(event.clone())
        }
        (
            MutationAction::EventDeletion,
            GoogleMutationResult::ResourceDeleted,
            MutationExpectation::EventDelete(identity),
        ) => VerifiedMutation::EventDelete(identity.clone()),
        (
            MutationAction::TaskListCreation | MutationAction::TaskListEdit,
            GoogleMutationResult::TaskListVerified(task_list),
            MutationExpectation::TaskListSave(expected),
        ) if task_list_matches_save_expectation(task_list, expected) => {
            VerifiedMutation::TaskListUpsert(task_list.clone())
        }
        (
            MutationAction::TaskListDeletion,
            GoogleMutationResult::ResourceDeleted,
            MutationExpectation::TaskListDelete(identity),
        ) => VerifiedMutation::TaskListDelete(identity.clone()),
        _ => return None,
    };
    Some(snapshot_reducer::apply(&mutation, snapshot))
}

fn task_list_matches_save_expectation(
    task_list: &TaskList,
    expected: &TaskListSaveExpectation,
) -> bool {
    task_list.title == expected.title
        && expected
            .identity
            .as_deref()
            .is_none_or(|identity| task_list.id == identity)
}

fn task_list_save_recovery_result(
    expected: &TaskListSaveExpectation,
    result: &GoogleMutationResult,
) -> Option<String> {
    match result {
        GoogleMutationResult::TaskListVerified(task_list)
            if task_list_matches_save_expectation(task_list, expected) =>
        {
            Some(task_list.id.clone())
        }
        _ => None,
    }
}

fn task_list_delete_recovery_result(
    expected_identity: &str,
    result: &GoogleMutationResult,
) -> Option<String> {
    matches!(result, GoogleMutationResult::ResourceDeleted).then(|| expected_identity.to_owned())
}

fn event_matches_save_expectation(event: &CalendarEvent, expected: &EventSaveExpectation) -> bool {
    event.status.as_deref() != Some("cancelled")
        && event.calendar_id == expected.calendar_id
        && expected
            .identity
            .as_ref()
            .is_none_or(|identity| event.identity() == *identity)
        && event.title == expected.summary
        && event_time_matches(&event.start, &expected.start)
        && event_time_matches(&event.end, &expected.end)
}

fn is_new_range_of_same_duration(
    event: &CalendarEvent,
    start: &EventTimeDraft,
    end: &EventTimeDraft,
) -> bool {
    match (start, end) {
        (EventTimeDraft::AllDay(start), EventTimeDraft::AllDay(end)) => {
            let Some(before) = event.start.date_only else {
                return false;
            };
            let Some(after) = event.end.date_only else {
                return false;
            };
            end > start
                && *start != before
                && end.as_naive_date() - start.as_naive_date()
                    == after.as_naive_date() - before.as_naive_date()
        }
        (
            EventTimeDraft::Timed { instant: start, .. },
            EventTimeDraft::Timed { instant: end, .. },
        ) => {
            let Some(before) = event.start.instant else {
                return false;
            };
            let Some(after) = event.end.instant else {
                return false;
            };
            end > start && *start != before && *end - *start == after - before
        }
        _ => false,
    }
}

fn is_valid_calendar_resize(
    event: &CalendarEvent,
    start: &EventTimeDraft,
    end: &EventTimeDraft,
    edge: CalendarResizeEdge,
) -> bool {
    let (
        EventTimeDraft::Timed {
            instant: start,
            time_zone: start_zone,
        },
        EventTimeDraft::Timed {
            instant: end,
            time_zone: end_zone,
        },
        Some(old_start),
        Some(old_end),
    ) = (start, end, event.start.instant, event.end.instant)
    else {
        return false;
    };
    let old_duration = old_end - old_start;
    let duration = *end - *start;
    let minimum = old_duration.min(chrono::Duration::minutes(5));
    let delta = duration - old_duration;
    old_duration > chrono::Duration::zero()
        && match edge {
            CalendarResizeEdge::Start => *end == old_end,
            CalendarResizeEdge::End => *start == old_start,
        }
        && start_zone == &event.start.time_zone_id
        && end_zone == &event.end.time_zone_id
        && duration >= minimum
        && !delta.is_zero()
        && (duration == minimum
            || (delta.num_seconds() % 900 == 0
                && delta == chrono::Duration::seconds(delta.num_seconds())))
}

fn event_time_matches(actual: &EventTime, expected: &EventTimeDraft) -> bool {
    match expected {
        EventTimeDraft::AllDay(date) => actual.is_all_day() && actual.date_only == Some(*date),
        EventTimeDraft::Timed { instant, time_zone } => {
            actual
                .instant
                .as_ref()
                .is_some_and(|value| value == instant)
                && time_zone
                    .as_deref()
                    .is_none_or(|zone| actual.time_zone_id.as_deref() == Some(zone))
        }
    }
}

fn task_matches_save_expectation(task: &GoogleTask, expected: &TaskSaveExpectation) -> bool {
    task.task_list_id == expected.task_list_id
        && expected
            .identity
            .as_ref()
            .is_none_or(|identity| task.selection_identity() == *identity)
        && task.title == expected.title
        && task.notes.as_deref().unwrap_or("") == expected.notes
        && task.due == expected.due
}

fn task_save_is_local_reminder_only(task: &GoogleTask, expected: &TaskSaveExpectation) -> bool {
    expected
        .identity
        .as_ref()
        .is_some_and(|identity| task.selection_identity() == *identity)
        && task.task_list_id == expected.task_list_id
        && task.title == expected.title
        && task.notes.as_deref().unwrap_or("") == expected.notes
        && task.due == expected.due
}

fn mutation_may_need_recovery(error: &GoogleMutationError) -> bool {
    !matches!(
        error,
        GoogleMutationError::AuthorizationRequired
            | GoogleMutationError::InvalidInput(_)
            | GoogleMutationError::PendingVerification
            | GoogleMutationError::JournalBusy
            | GoogleMutationError::JournalCorrupt
            | GoogleMutationError::JournalUnavailable
            | GoogleMutationError::Unsubmitted
            | GoogleMutationError::Runner(
                GoogleRunnerError::Request(_)
                    | GoogleRunnerError::MutationUnsubmitted(_)
                    | GoogleRunnerError::InvalidInvocation
            )
    )
}

impl CalendarApp {
    fn show_workspace(
        &mut self,
        root_ui: &mut egui::Ui,
        environment: ProductUiEnvironment,
    ) -> Vec<ProductIntent> {
        let render_snapshot = self
            .event_move_preview
            .as_ref()
            .map_or(&self.snapshot, |preview| &preview.display_snapshot);
        let intents = self
            .product_ui
            .show(root_ui, render_snapshot, environment, self.status);
        if self.event_move_preview.is_some() {
            let busy = self.mutation_in_flight || self.mutation_recovery_in_progress;
            egui::Area::new(egui::Id::unique("calendar-event-move-pending"))
                .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-18.0, -18.0))
                .order(egui::Order::Foreground)
                .interactable(false)
                .show(root_ui.ctx(), |ui| {
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(10, 7))
                        .corner_radius(8)
                        .fill(environment.palette.surface)
                        .stroke(egui::Stroke::new(1.0, environment.palette.divider))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if busy {
                                    crate::ui_controls::busy_spinner(
                                        ui,
                                        environment.palette,
                                        16.0,
                                        "Проверяем перенос",
                                    );
                                }
                                ui.label(if busy {
                                    "Проверяем перенос в Google…"
                                } else {
                                    "Перенос не подтверждён"
                                });
                            });
                        });
                });
        }
        intents
    }

    /// Native menu commands and egui shortcuts share one workspace dispatcher.
    pub fn dispatch_native_workspace_action(
        &mut self,
        action: crate::shortcut_preferences::WorkspaceShortcutAction,
    ) {
        if !self.native_workspace_action_enabled(action) {
            return;
        }
        let environment = self.environment();
        let mut intents = Vec::new();
        self.product_ui.dispatch_workspace_action(
            action,
            &self.snapshot,
            environment,
            self.status,
            &mut intents,
        );
        for intent in intents {
            self.handle_intent(intent);
        }
    }

    /// Keep unavailable workspace commands disabled in the host's AppKit menu.
    pub fn native_workspace_action_enabled(
        &self,
        action: crate::shortcut_preferences::WorkspaceShortcutAction,
    ) -> bool {
        use crate::shortcut_preferences::WorkspaceShortcutAction::{NewItem, Refresh};

        !self.demo_mode
            && !self.egui_context.text_edit_focused()
            && (!matches!(action, NewItem | Refresh)
                || (!self.mutation_in_flight && !self.mutation_recovery_in_progress))
            && self
                .product_ui
                .workspace_action_enabled(action, self.environment(), self.status)
    }
}

impl eframe::App for CalendarApp {
    fn persist_egui_memory(&self) -> bool {
        !self.demo_mode
    }

    fn ui(&mut self, root_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.process_background_messages();
        #[cfg(target_vendor = "apple")]
        self.sync_native_updater();
        root_ui
            .ctx()
            .set_theme(appearance_theme_preference(self.app_preferences.appearance));
        self.product_ui.set_theme(root_ui.ctx().theme());
        // Refresh can restart an idle recovery; suppress duplicates only
        // while a mutation or a recovery is actively being processed.
        self.product_ui.set_toolbar_refresh_blocked(
            self.mutation_in_flight || self.mutation_recovery_in_progress,
        );
        self.product_ui.set_google_sign_out_available(
            !self.demo_mode
                && self.active_transport == GoogleTransportKind::Rest
                && self.transport_session.is_some(),
        );
        self.maybe_refresh_automatic_notifications();
        let environment = self.environment();
        self.product_ui
            .set_can_create_calendars(self.can_create_calendars());
        let feedback_open = self.feedback.is_some();
        self.product_ui.set_app_feedback_open(feedback_open);
        let product_modal_before_frame = self.product_ui.has_modal();
        let intents = self.show_workspace(root_ui, environment);
        let product_modal_drawn =
            !feedback_open && (product_modal_before_frame || self.product_ui.has_modal());
        for intent in intents {
            self.handle_intent(intent);
        }
        #[cfg(target_vendor = "apple")]
        self.sync_native_updater();
        if !product_modal_drawn && self.feedback.is_none() {
            self.show_selected_resource(root_ui.ctx());
        }
        if !product_modal_drawn && let Some(message) = self.feedback.clone() {
            let dialog = ui_dialog::show(
                root_ui.ctx(),
                "workspace-feedback",
                "Календарь",
                420.0,
                |ui, layout| {
                    layout.body(ui, |ui| {
                        ui.label(message);
                    });
                    layout
                        .split_footer(
                            ui,
                            |_| (),
                            |ui| ui_dialog::button(ui, "Закрыть", true).clicked(),
                        )
                        .1
                },
            );
            if dialog.inner || dialog.should_close() {
                self.feedback = None;
            }
        }
        if matches!(
            self.status,
            WorkspaceUiStatus::Loading | WorkspaceUiStatus::SigningIn
        ) {
            root_ui
                .ctx()
                .request_repaint_after(Duration::from_millis(100));
        }
        if self.identity.is_some()
            && self
                .notification_preferences
                .automatic_notifications_enabled
        {
            root_ui
                .ctx()
                .request_repaint_after(AUTOMATIC_NOTIFICATION_REFRESH_INTERVAL);
        }
    }
}

impl Drop for CalendarApp {
    fn drop(&mut self) {
        if let Some(cancellation) = &self.sign_in_cancellation {
            cancellation.cancel();
        }
        self.cancel_refresh();
        if let Some(cancellation) = &self.automatic_notification_cancellation {
            cancellation.cancel();
        }
    }
}

fn appearance_theme_preference(appearance: AppearancePreference) -> egui::ThemePreference {
    match appearance {
        AppearancePreference::System => egui::ThemePreference::System,
        AppearancePreference::Light => egui::ThemePreference::Light,
        AppearancePreference::Dark => egui::ThemePreference::Dark,
    }
}

fn visuals_for_theme(theme: egui::Theme) -> egui::Visuals {
    crate::ui_controls::visuals_for_theme(theme)
}

/// Redacted, preview-only diagnostics. Fixed labels and numeric HTTP status
/// do not disclose the request, response body or profile.
struct AccountPreviewHttp(GoogleURLSessionHTTPClient);

impl GoogleHttpClient for AccountPreviewHttp {
    fn send(
        &self,
        request: &crate::google_runner::GoogleHttpRequest,
        output_limit: usize,
        cancellation: Option<&dyn ReadCancellation>,
    ) -> Result<crate::google_runner::GoogleHttpResponse, HttpFailure> {
        let response = self.0.send(request, output_limit, cancellation);
        let stage = match request.url.as_str() {
            crate::google_oauth::GOOGLE_TOKEN_URI => Some("oauth-refresh"),
            "https://openidconnect.googleapis.com/v1/userinfo" => Some("oauth-subject-check"),
            _ => None,
        };
        if let Some(stage) = stage {
            match &response {
                Ok(response) => eprintln!(
                    "g-calendar account preview: {stage}=HTTP {}",
                    response.status_code
                ),
                Err(_) => eprintln!("g-calendar account preview: {stage}=transport-failed"),
            }
        }
        response
    }
}

fn read_account_preview(
    secrets: &dyn SecretStoring,
    http: Arc<dyn GoogleHttpClient>,
    range: &CalendarDateRange,
    cancellation: &dyn ReadCancellation,
) -> Result<WorkspaceSnapshot, GoogleReadError> {
    use crate::google_runner::TokenFailure;
    let token_error = |failure| GoogleReadError::Runner(GoogleRunnerError::Token(failure));
    let diagnose_record = |record, error| {
        let failure = match error {
            GoogleCredentialStoreError::Unavailable => "keychain-access-failed",
            GoogleCredentialStoreError::Authentication => "saved-record-invalid",
        };
        eprintln!("g-calendar account preview: {record}={failure}");
        token_error(TokenFailure::Authentication)
    };
    let configuration = load_configuration(secrets)
        .map_err(|error| diagnose_record("configuration", error))?
        .ok_or_else(|| token_error(TokenFailure::SetupRequired))?;
    let credential = load_credential(secrets)
        .map_err(|error| diagnose_record("credential", error))?
        .ok_or_else(|| token_error(TokenFailure::SetupRequired))?;
    if credential.client_id != configuration.client_id() {
        eprintln!("g-calendar account preview: saved-account=client-mismatch");
        return Err(token_error(TokenFailure::Authentication));
    }
    if !credential.validate_for(&configuration) {
        eprintln!("g-calendar account preview: saved-account=invalid-credential-or-scopes");
        return Err(token_error(TokenFailure::Authentication));
    }
    let executor = ReadOnlyGoogleExecutor(GoogleTransportRuntime::new_rest(
        http,
        configuration,
        credential,
    ));
    refresh_snapshot(
        &executor,
        &mut WorkspaceSnapshot::empty(),
        range,
        cancellation,
    )
}

fn refresh_snapshot(
    executor: &dyn GoogleRequestExecutor,
    snapshot: &mut WorkspaceSnapshot,
    range: &CalendarDateRange,
    cancellation: &dyn ReadCancellation,
) -> Result<WorkspaceSnapshot, GoogleReadError> {
    let clock = SystemRunnerClock;
    let reader = GoogleReadService::new(executor, &clock);

    let calendars = reader.calendars(Some(cancellation))?;
    let task_lists = reader.task_lists(Some(cancellation))?;
    let mut tasks = read_tasks(&reader, &task_lists, cancellation)?;
    tasks.retain(|task| !task.deleted);
    let calendar_ids: Vec<_> = calendars
        .iter()
        .map(|calendar| calendar.id.clone())
        .collect();
    let events = read_events(&reader, &calendar_ids, range, cancellation)?;

    let fetched_at = Utc::now();
    snapshot.calendars = calendars;
    snapshot.task_lists = task_lists;
    snapshot.tasks = tasks;
    snapshot.fetched_at = fetched_at;
    snapshot.tasks_fetched_at = Some(fetched_at);
    snapshot.calendar_metadata_fetched_at = Some(fetched_at);
    let stored = CalendarRangeCache::storing(events, range, &calendar_ids, fetched_at, snapshot);
    let activated = CalendarRangeCache::activate(range, &stored, fetched_at).unwrap_or(stored);
    Ok(activated)
}

fn read_tasks(
    reader: &GoogleReadService<'_>,
    task_lists: &[crate::domain::TaskList],
    cancellation: &dyn ReadCancellation,
) -> Result<Vec<GoogleTask>, GoogleReadError> {
    let mut tasks = Vec::new();
    for batch in task_lists.chunks(MAX_PARALLEL_READS) {
        let results = thread::scope(|scope| {
            batch
                .iter()
                .map(|task_list| {
                    scope.spawn(move || reader.tasks(&task_list.id, Some(cancellation)))
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(thread::ScopedJoinHandle::join)
                .collect::<Vec<_>>()
        });
        for result in results {
            tasks.extend(result.map_err(|_| GoogleReadError::ApiFailure)??);
        }
    }
    Ok(tasks)
}

fn read_events(
    reader: &GoogleReadService<'_>,
    calendar_ids: &[String],
    range: &CalendarDateRange,
    cancellation: &dyn ReadCancellation,
) -> Result<Vec<CalendarEvent>, GoogleReadError> {
    let mut events = Vec::new();
    for batch in calendar_ids.chunks(MAX_PARALLEL_READS) {
        let results = thread::scope(|scope| {
            batch
                .iter()
                .map(|calendar_id| {
                    scope.spawn(move || reader.events(calendar_id, range, Some(cancellation)))
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(thread::ScopedJoinHandle::join)
                .collect::<Vec<_>>()
        });
        for result in results {
            events.extend(result.map_err(|_| GoogleReadError::ApiFailure)??);
        }
    }
    Ok(events)
}

fn ensure_configuration(
    configuration: &GoogleOAuthClientConfiguration,
    secrets: &dyn SecretStoring,
) -> Result<(), GoogleCredentialStoreError> {
    match load_configuration(secrets)? {
        Some(stored) if stored == *configuration => Ok(()),
        Some(_) => Err(GoogleCredentialStoreError::Authentication),
        None => store_configuration(configuration, secrets),
    }
}

fn bundled_configuration() -> Option<GoogleOAuthClientConfiguration> {
    let (_, after_key) =
        include_str!("../resources/Info.plist").split_once("<key>GoogleOAuthClientID</key>")?;
    let (_, after_start) = after_key.split_once("<string>")?;
    let (client_id, _) = after_start.split_once("</string>")?;
    GoogleOAuthClientConfiguration::bundled(client_id.trim())
}

#[cfg(test)]
mod tests {
    use super::{
        AppearancePreference, BackgroundMessage, CalendarApp, CalendarDatePolicy,
        CalendarPresentationMode, CompletedTaskDeletionOutcome, EventSaveExpectation,
        FavoriteUpdateError, GoogleTransportKind, LoginItemServicing, MutationAction,
        MutationExpectation, MutationMessage, ProductTransport, ProductUiEnvironment,
        SupportProvider, TaskCompletionExpectation, TaskListSaveExpectation, TaskMoveExpectation,
        TaskReminderObservation, TaskReorderExpectation, TaskSaveExpectation, VerifiedTaskMove,
        appearance_theme_preference, apply_user_mutation_result, automatic_notification_read_range,
        demo_mode_blocks_intent, demo_workspace_snapshot, event_matches_save_expectation,
        event_patch_from_form, event_time_text, login_item_settings_display,
        prepare_task_move_metadata, profile_event_reminder_store, read_exact_event_with_executor,
        read_exact_task_with_executor, read_profile_favorite_task_ids,
        recover_task_ordering_result, reorder_previous_sibling, scoped_task_reminder_identifier,
        system_first_weekday, task_list_delete_recovery_result, task_list_matches_save_expectation,
        task_list_save_recovery_result, task_matches_save_expectation,
        task_move_expectation_from_verified_context, task_move_source, task_patch_from_form,
        task_reminder_request, task_reminder_request_for_transport,
        task_save_is_local_reminder_only, update_task_favorite, visuals_for_theme,
    };
    use crate::automatic_notifications::{
        AutomaticNotificationRead, AutomaticNotificationRequest, automatic_notification_identifier,
    };
    use crate::diagnostics::{DiagnosticEvent, DiagnosticsLogger};
    use crate::domain::{
        CalendarEvent, CalendarEventIdentity, CalendarInfo, DateOnly, EventTime,
        GooglePopupReminder, GoogleTask, TaskList, TaskSelectionIdentity,
    };
    use crate::google_credentials::{GoogleOAuthCredential, account_namespace};
    use crate::google_gws::{GoogleGwsExecutor, GwsProcessFailure, GwsProcessLaunching};
    use crate::google_mutations::MutationDraftValue;
    use crate::google_mutations::{
        EventDraft, EventPatch, EventTimeDraft, GoogleMutationError, GoogleMutationResult,
        GoogleMutationService, MemoryMutationJournalStore,
    };
    use crate::google_oauth::GoogleOAuthClientConfiguration;
    use crate::google_request::{
        GoogleOperation, GoogleRequest, GoogleRequestBuilder, HttpMethod, MutationAuthorization,
    };
    use crate::google_runner::{
        GoogleHttpClient, GoogleHttpRequest, GoogleHttpResponse, GoogleRunnerError, HttpFailure,
        ProcessResult, ReadCancellation, RunnerClock, UnknownOutcomeReason,
    };
    use crate::google_service::GoogleRequestExecutor;
    use crate::local_event_reminders::{LocalEventReminderStoring, MemoryLocalEventReminderStore};
    use crate::local_task_metadata::{
        LocalTaskMetadata, LocalTaskMetadataError, LocalTaskMetadataIdentity,
        LocalTaskMetadataMigration, LocalTaskMetadataStoring, MemoryLocalTaskMetadataStore,
    };
    use crate::macos_login_item::{DisabledLoginItemService, LoginItemStatus};
    use crate::macos_notifications::{
        AUTOMATIC_NOTIFICATION_PREFIX, EventReminderObservation, EventReminderRead,
        MemoryNotificationCenter, NotificationAuthorization, NotificationCenter, NotificationError,
        NotificationRequest, NotificationStatus,
    };
    use crate::macos_preferences::{
        DiagnosticsPreferencesStorage, GoogleTransportPreferencesStorage,
        StartupPreferencesStorage, WorkspaceShortcutPreferencesStorage,
    };
    use crate::notification_preferences::{
        FileNotificationPreferencesStore, NotificationPreferences,
    };
    use crate::product_ui::WorkspaceUiStatus;
    use crate::product_ui::{ProductIntent, ProductUiState, TaskFormData};
    use crate::shortcut_preferences::{
        WorkspaceShortcutAction, WorkspaceShortcutBinding, WorkspaceShortcutSettings,
    };
    use crate::snapshot_store::{MemorySnapshotStore, SnapshotStoring};
    use crate::task_ordering::TaskSortMode;
    use crate::workspace_snapshot::WorkspaceSnapshot;
    use chrono::{DateTime, Datelike, Utc};
    use chrono_tz::Tz;
    use eframe::egui;
    use serde_json::{Value, json};
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn task(id: &str, list_id: &str, completed: bool) -> GoogleTask {
        GoogleTask {
            id: id.to_owned(),
            task_list_id: list_id.to_owned(),
            title: format!("{list_id} task"),
            notes: None,
            due: None,
            completed,
            deleted: false,
            updated: None,
            position: None,
            parent: None,
        }
    }

    fn positioned_task(id: &str, list_id: &str, position: &str) -> GoogleTask {
        let mut task = task(id, list_id, false);
        task.position = Some(position.to_owned());
        task
    }

    fn task_list(id: &str, title: &str) -> TaskList {
        TaskList {
            id: id.to_owned(),
            title: title.to_owned(),
            updated: None,
        }
    }

    fn profile(value: char) -> String {
        std::iter::repeat_n(value, 64).collect()
    }

    #[test]
    fn mutation_actions_map_to_closed_google_operation_categories() {
        let cases = [
            (MutationAction::TaskCompletion, GoogleOperation::TaskPatch),
            (MutationAction::TaskReorder, GoogleOperation::TaskReorder),
            (MutationAction::TaskMove, GoogleOperation::TaskMove),
            (MutationAction::TaskCreation, GoogleOperation::TaskInsert),
            (MutationAction::TaskEdit, GoogleOperation::TaskPatch),
            (MutationAction::TaskDeletion, GoogleOperation::TaskDelete),
            (MutationAction::EventCreation, GoogleOperation::EventInsert),
            (MutationAction::EventEdit, GoogleOperation::EventPatch),
            (MutationAction::EventDeletion, GoogleOperation::EventDelete),
            (
                MutationAction::TaskListCreation,
                GoogleOperation::TaskListInsert,
            ),
            (MutationAction::TaskListEdit, GoogleOperation::TaskListPatch),
            (
                MutationAction::TaskListDeletion,
                GoogleOperation::TaskListDelete,
            ),
        ];

        for (action, operation) in cases {
            assert_eq!(action.google_operation(), operation);
        }
    }

    #[test]
    fn uncertain_app_mutation_logs_only_the_safe_final_outcome() {
        let directory = std::env::temp_dir().join(format!(
            "g-calendar-app-mutation-diagnostics-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let logger = Arc::new(DiagnosticsLogger::new(&directory, true).unwrap());
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.diagnostics = Some(Arc::clone(&logger));
        app.mutation_in_flight = true;

        let identity = TaskSelectionIdentity {
            task_list_id: "private-list-identity".to_owned(),
            task_id: "private-task-identity".to_owned(),
        };
        app.sender
            .send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation: app.generation,
                action: MutationAction::TaskEdit,
                expectation: MutationExpectation::TaskSave(TaskSaveExpectation {
                    identity: Some(identity),
                    task_list_id: "private-list-identity".to_owned(),
                    title: "private user title".to_owned(),
                    notes: "private user notes".to_owned(),
                    due: None,
                    local_reminder_at: None,
                }),
                result: Err(GoogleMutationError::OutcomeUnknown),
            })))
            .unwrap();
        app.process_background_messages();
        logger.flush().unwrap();

        let entries = std::fs::read_dir(logger.directory())
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .flat_map(|contents| {
                contents
                    .lines()
                    .map(|line| serde_json::from_str::<Value>(line).unwrap())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["event"], "mutationFinished");
        assert_eq!(entries[0]["operation"], "tasks.tasks.patch");
        assert_eq!(entries[0]["outcome"], "pendingVerification");
        let keys = entries[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        assert!(keys.is_subset(&HashSet::from(["time", "event", "operation", "outcome"])));

        app.diagnostics = None;
        drop(logger);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[derive(Clone)]
    struct MemoryWorkspaceShortcutStorage {
        settings: Arc<Mutex<WorkspaceShortcutSettings>>,
        saves: Arc<AtomicUsize>,
        can_save: Arc<AtomicBool>,
    }

    impl WorkspaceShortcutPreferencesStorage for MemoryWorkspaceShortcutStorage {
        fn load(&self) -> WorkspaceShortcutSettings {
            self.settings.lock().unwrap().clone()
        }

        fn save(&mut self, settings: &WorkspaceShortcutSettings) -> bool {
            self.saves.fetch_add(1, Ordering::Relaxed);
            let can_save = self.can_save.load(Ordering::Relaxed);
            if can_save {
                *self.settings.lock().unwrap() = settings.clone();
            }
            can_save
        }
    }

    #[derive(Clone)]
    struct MemoryDiagnosticsPreferencesStorage {
        enabled: Arc<AtomicBool>,
        saves: Arc<AtomicUsize>,
        can_save: Arc<AtomicBool>,
    }

    impl DiagnosticsPreferencesStorage for MemoryDiagnosticsPreferencesStorage {
        fn enabled(&self) -> bool {
            self.enabled.load(Ordering::Relaxed)
        }

        fn save_enabled(&mut self, enabled: bool) -> bool {
            self.saves.fetch_add(1, Ordering::Relaxed);
            if self.can_save.load(Ordering::Relaxed) {
                self.enabled.store(enabled, Ordering::Relaxed);
                true
            } else {
                false
            }
        }
    }

    #[derive(Default)]
    struct MemoryStartupPreferencesStorage {
        completed: bool,
        automatic_updates_enabled: Option<bool>,
    }

    impl StartupPreferencesStorage for MemoryStartupPreferencesStorage {
        fn completed(&self) -> bool {
            self.completed
        }

        fn automatic_updates_enabled(&self) -> bool {
            self.automatic_updates_enabled.unwrap_or(true)
        }

        fn save_automatic_updates_enabled(&mut self, enabled: bool) -> bool {
            self.automatic_updates_enabled = Some(enabled);
            true
        }

        fn mark_completed(&mut self) -> bool {
            self.completed = true;
            true
        }
    }

    #[derive(Default)]
    struct MemoryGoogleTransportPreferencesStorage {
        preferences: super::GoogleTransportPreferences,
    }

    impl GoogleTransportPreferencesStorage for MemoryGoogleTransportPreferencesStorage {
        fn load(&self) -> super::GoogleTransportPreferences {
            self.preferences.clone()
        }

        fn save_requested_transport(&mut self, transport: super::GoogleTransportKind) -> bool {
            self.preferences.set_requested_transport(transport);
            true
        }

        fn save_gws_executable(
            &mut self,
            executable: &crate::google_transport::GwsExecutablePreference,
        ) -> bool {
            self.preferences
                .set_gws_executable_path(executable.as_user_defaults_value())
                .is_ok()
        }
    }

    #[derive(Clone)]
    struct FakeLoginItemService {
        status: Rc<Cell<LoginItemStatus>>,
        set_calls: Rc<Cell<usize>>,
        settings_calls: Rc<Cell<usize>>,
    }

    impl Default for FakeLoginItemService {
        fn default() -> Self {
            Self {
                status: Rc::new(Cell::new(LoginItemStatus::NotRegistered)),
                set_calls: Rc::new(Cell::new(0)),
                settings_calls: Rc::new(Cell::new(0)),
            }
        }
    }

    impl LoginItemServicing for FakeLoginItemService {
        fn status(&self) -> Result<LoginItemStatus, crate::macos_login_item::LoginItemError> {
            Ok(self.status.get())
        }

        fn set_enabled(
            &self,
            enabled: bool,
        ) -> Result<LoginItemStatus, crate::macos_login_item::LoginItemError> {
            self.set_calls.set(self.set_calls.get() + 1);
            let status = if enabled {
                LoginItemStatus::Enabled
            } else {
                LoginItemStatus::NotRegistered
            };
            self.status.set(status);
            Ok(status)
        }

        fn open_settings(&self) -> Result<(), crate::macos_login_item::LoginItemError> {
            self.settings_calls.set(self.settings_calls.get() + 1);
            Ok(())
        }
    }

    #[test]
    fn task_favorite_uses_profile_scope_and_preserves_reminder_metadata() {
        let store = MemoryLocalTaskMetadataStore::default();
        let namespace = profile('a');
        let identity = LocalTaskMetadataIdentity::new(namespace.clone(), "task-1").unwrap();
        let reminder_at = DateTime::parse_from_rfc3339("2026-12-10T09:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        store
            .set(
                &identity,
                LocalTaskMetadata {
                    reminder_at: Some(reminder_at),
                    favorite: false,
                },
            )
            .unwrap();

        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.tasks.push(task("task-1", "list-1", false));
        let mut product_ui = ProductUiState::default();
        let selection = TaskSelectionIdentity {
            task_list_id: "list-1".to_owned(),
            task_id: "task-1".to_owned(),
        };
        update_task_favorite(
            &mut product_ui,
            &snapshot,
            Some(&namespace),
            Some(&store),
            &selection,
            true,
        )
        .unwrap();

        assert!(product_ui.is_task_favorite("task-1"));
        let saved = store.metadata(&identity).unwrap();
        assert!(saved.favorite);
        assert_eq!(saved.reminder_at, Some(reminder_at));
        assert!(
            !store
                .metadata(&LocalTaskMetadataIdentity::new(profile('b'), "task-1").unwrap())
                .unwrap()
                .favorite
        );
        assert_eq!(
            read_profile_favorite_task_ids(Some(&namespace), Some(&store), &snapshot).unwrap(),
            HashSet::from(["task-1".to_owned()])
        );
        assert!(
            read_profile_favorite_task_ids(Some(&profile('b')), Some(&store), &snapshot)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn task_reminder_choice_persists_before_scheduling_and_preserves_favorite() {
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let namespace = profile('a');
        let task = task("task-1", "list-1", false);
        let identity = LocalTaskMetadataIdentity::new(namespace.clone(), task.id.clone()).unwrap();
        let store = Arc::new(MemoryLocalTaskMetadataStore::default());
        store
            .set(
                &identity,
                LocalTaskMetadata {
                    reminder_at: None,
                    favorite: true,
                },
            )
            .unwrap();
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_authorization(NotificationAuthorization::Authorized);
        app.identity = Some(namespace.clone());
        app.task_metadata_store = Some(store.clone());
        app.notification_center = center.clone();
        let fire_date = Utc::now() + chrono::Duration::minutes(10);

        assert!(app.apply_task_reminder_choice(&task, Some(fire_date)));
        app.process_background_messages();

        let metadata = store.metadata(&identity).unwrap();
        assert_eq!(metadata.reminder_at, Some(fire_date));
        assert!(metadata.favorite);
        let identifier = scoped_task_reminder_identifier(&namespace, &task.id).unwrap();
        assert!(app_notification_ids(&center).contains(&identifier));
    }

    #[test]
    fn denied_task_reminder_keeps_local_metadata_and_explicit_enable_requests_permission() {
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let namespace = profile('b');
        let task = task("task-2", "list-1", false);
        let identity = LocalTaskMetadataIdentity::new(namespace.clone(), task.id.clone()).unwrap();
        let store = Arc::new(MemoryLocalTaskMetadataStore::default());
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_permission_request_result(false);
        app.identity = Some(namespace);
        app.task_metadata_store = Some(store.clone());
        app.notification_center = center.clone();

        let fire_date = Utc::now() + chrono::Duration::minutes(10);
        assert!(app.apply_task_reminder_choice(&task, Some(fire_date)));
        app.process_background_messages();

        assert_eq!(
            store.metadata(&identity).unwrap().reminder_at,
            Some(fire_date)
        );
        assert_eq!(
            notification_center_status(&center).authorization,
            NotificationAuthorization::Denied
        );
        assert!(app_notification_ids(&center).is_empty());
    }

    #[test]
    fn task_reminder_scheduler_failure_keeps_metadata_and_reminder_only_edit_never_mutates_google()
    {
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let namespace = profile('c');
        let task = task("task-3", "list-1", false);
        let identity = LocalTaskMetadataIdentity::new(namespace.clone(), task.id.clone()).unwrap();
        let store = Arc::new(MemoryLocalTaskMetadataStore::default());
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_authorization(NotificationAuthorization::Authorized);
        center.fail_next_schedule();
        app.identity = Some(namespace.clone());
        app.task_metadata_store = Some(store.clone());
        app.notification_center = center.clone();

        let fire_date = Utc::now() + chrono::Duration::minutes(10);
        assert!(app.apply_task_reminder_choice(&task, Some(fire_date)));
        app.process_background_messages();

        assert_eq!(
            store.metadata(&identity).unwrap().reminder_at,
            Some(fire_date)
        );
        assert!(app_notification_ids(&center).is_empty());

        let expected = TaskSaveExpectation {
            identity: Some(task.selection_identity()),
            task_list_id: task.task_list_id.clone(),
            title: task.title.clone(),
            notes: String::new(),
            due: None,
            local_reminder_at: Some(fire_date),
        };
        assert!(task_save_is_local_reminder_only(&task, &expected));
    }

    #[test]
    fn disabling_task_reminder_clears_only_its_profile_metadata_and_delivered_request() {
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let namespace = profile('d');
        let task = task("task-4", "list-1", false);
        let identity = LocalTaskMetadataIdentity::new(namespace.clone(), task.id.clone()).unwrap();
        let other_profile_identity =
            LocalTaskMetadataIdentity::new(profile('f'), task.id.clone()).unwrap();
        let store = Arc::new(MemoryLocalTaskMetadataStore::default());
        store
            .set(
                &identity,
                LocalTaskMetadata {
                    reminder_at: Some(Utc::now() + chrono::Duration::minutes(10)),
                    favorite: true,
                },
            )
            .unwrap();
        store
            .set(
                &other_profile_identity,
                LocalTaskMetadata {
                    reminder_at: Some(Utc::now() + chrono::Duration::minutes(20)),
                    favorite: false,
                },
            )
            .unwrap();
        let center = Rc::new(MemoryNotificationCenter::default());
        let request = task_reminder_request(
            &namespace,
            &task,
            Utc::now() + chrono::Duration::minutes(10),
        )
        .unwrap();
        center.mark_delivered(request);
        app.identity = Some(namespace);
        app.task_metadata_store = Some(store.clone());
        app.notification_center = center.clone();

        assert!(app.apply_task_reminder_choice(&task, None));
        app.process_background_messages();
        assert!(
            app.feedback.is_none(),
            "a normal cancellation needs no modal"
        );

        let metadata = store.metadata(&identity).unwrap();
        assert_eq!(metadata.reminder_at, None);
        assert!(metadata.favorite);
        assert!(
            store
                .metadata(&other_profile_identity)
                .unwrap()
                .reminder_at
                .is_some()
        );
        assert_eq!(notification_center_status(&center).delivered_count, 0);
    }

    #[test]
    fn verified_task_completion_cancels_pending_and_delivered_but_keeps_local_metadata() {
        let task = task("complete-me", "list-1", false);
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.tasks.push(task.clone());
        let (mut app, _) = synthetic_calendar_app(snapshot);
        let namespace = profile('d');
        let identity = LocalTaskMetadataIdentity::new(namespace.clone(), task.id.clone()).unwrap();
        let fire_date = Utc::now() + chrono::Duration::minutes(10);
        let metadata_store = Arc::new(MemoryLocalTaskMetadataStore::default());
        metadata_store
            .set(
                &identity,
                LocalTaskMetadata {
                    reminder_at: Some(fire_date),
                    favorite: true,
                },
            )
            .unwrap();
        let center = Rc::new(MemoryNotificationCenter::default());
        let request = task_reminder_request(&namespace, &task, fire_date).unwrap();
        seed_notification(&center, request.clone());
        center.mark_delivered(request);
        app.identity = Some(namespace);
        app.task_metadata_store = Some(metadata_store.clone());
        app.notification_center = center.clone();

        deliver_mutation_success(
            &mut app,
            MutationAction::TaskCompletion,
            MutationExpectation::TaskCompletion(TaskCompletionExpectation {
                identity: task.selection_identity(),
                completed: true,
            }),
            GoogleMutationResult::TaskVerified(GoogleTask {
                completed: true,
                ..task
            }),
        );

        assert!(app_notification_ids(&center).is_empty());
        assert_eq!(notification_center_status(&center).delivered_count, 0);
        assert_eq!(
            metadata_store.metadata(&identity).unwrap().reminder_at,
            Some(fire_date)
        );
        assert!(metadata_store.metadata(&identity).unwrap().favorite);
    }

    #[test]
    fn verified_task_delete_removes_metadata_only_after_notification_cancel() {
        let task = task("delete-me", "list-1", false);
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.tasks.push(task.clone());
        let (mut app, _) = synthetic_calendar_app(snapshot);
        let namespace = profile('e');
        let identity = LocalTaskMetadataIdentity::new(namespace.clone(), task.id.clone()).unwrap();
        let fire_date = Utc::now() + chrono::Duration::minutes(10);
        let metadata_store = Arc::new(MemoryLocalTaskMetadataStore::default());
        metadata_store
            .set(
                &identity,
                LocalTaskMetadata {
                    reminder_at: Some(fire_date),
                    favorite: true,
                },
            )
            .unwrap();
        let center = Rc::new(MemoryNotificationCenter::default());
        let request = task_reminder_request(&namespace, &task, fire_date).unwrap();
        seed_notification(&center, request.clone());
        center.mark_delivered(request);
        app.identity = Some(namespace);
        app.task_metadata_store = Some(metadata_store.clone());
        app.notification_center = center.clone();

        deliver_mutation_success(
            &mut app,
            MutationAction::TaskDeletion,
            MutationExpectation::TaskDelete(task.selection_identity()),
            GoogleMutationResult::ResourceDeleted,
        );

        assert!(app.snapshot.tasks.is_empty());
        assert_eq!(
            metadata_store.metadata(&identity).unwrap(),
            LocalTaskMetadata::default()
        );
        assert!(app_notification_ids(&center).is_empty());
        assert_eq!(notification_center_status(&center).delivered_count, 0);
    }

    #[test]
    fn recovered_verified_completion_cancels_notification_and_retains_metadata() {
        let task = task("complete-after-restart", "list-1", false);
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.tasks.push(task.clone());
        let (mut app, _) = synthetic_calendar_app(snapshot);
        let namespace = profile('e');
        let identity = LocalTaskMetadataIdentity::new(namespace.clone(), task.id.clone()).unwrap();
        let fire_date = Utc::now() + chrono::Duration::minutes(10);
        let store = Arc::new(MemoryLocalTaskMetadataStore::default());
        store
            .set(
                &identity,
                LocalTaskMetadata {
                    reminder_at: Some(fire_date),
                    favorite: true,
                },
            )
            .unwrap();
        let center = Rc::new(MemoryNotificationCenter::default());
        let request = task_reminder_request(&namespace, &task, fire_date).unwrap();
        seed_notification(&center, request);
        app.identity = Some(namespace);
        app.task_metadata_store = Some(store.clone());
        app.notification_center = center.clone();
        app.pending_task_completion_recovery = Some(TaskCompletionExpectation {
            identity: task.selection_identity(),
            completed: true,
        });
        let mut completed = task;
        completed.completed = true;

        deliver_recovery_with_operation(
            &mut app,
            Some(GoogleOperation::TaskPatch),
            GoogleMutationResult::TaskVerified(completed),
        );

        assert!(app_notification_ids(&center).is_empty());
        assert_eq!(
            store.metadata(&identity).unwrap().reminder_at,
            Some(fire_date)
        );
        assert!(store.metadata(&identity).unwrap().favorite);
    }

    #[test]
    fn failed_move_notification_cancel_keeps_source_metadata_and_restart_marker() {
        let namespace = profile('f');
        let source = LocalTaskMetadataIdentity::new(namespace.clone(), "old-task").unwrap();
        let destination = LocalTaskMetadataIdentity::new(namespace.clone(), "new-task").unwrap();
        let migration =
            LocalTaskMetadataMigration::new(source.clone(), destination.clone()).unwrap();
        let store = Arc::new(MemoryLocalTaskMetadataStore::default());
        let reminder: DateTime<Utc> = "2026-12-13T10:00:00Z".parse().unwrap();
        store
            .set(
                &source,
                LocalTaskMetadata {
                    reminder_at: Some(reminder),
                    favorite: true,
                },
            )
            .unwrap();
        store.prepare_migration(&source, &destination).unwrap();
        store.record_verified_migration(&migration).unwrap();
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.identity = Some(namespace.clone());
        app.task_metadata_store = Some(store.clone());
        app.sender
            .send(BackgroundMessage::TaskReminderOperation {
                generation: app.task_reminder_generation,
                namespace: namespace.clone(),
                task_id: "old-task".to_owned(),
                operation: super::TaskReminderOperationKind::FinishMoveMigration {
                    migration: migration.clone(),
                },
                result: Err(NotificationError::NativeFailure),
            })
            .unwrap();
        app.process_background_messages();

        assert_eq!(store.metadata(&source).unwrap().reminder_at, Some(reminder));
        assert_eq!(
            store.pending_verified_migrations(&namespace).unwrap(),
            [migration]
        );
    }

    #[test]
    fn failed_confirmed_delete_cancel_keeps_task_metadata() {
        let namespace = profile('c');
        let identity = LocalTaskMetadataIdentity::new(namespace.clone(), "task-1").unwrap();
        let fire_date = Utc::now() + chrono::Duration::minutes(10);
        let store = Arc::new(MemoryLocalTaskMetadataStore::default());
        store
            .set(
                &identity,
                LocalTaskMetadata {
                    reminder_at: Some(fire_date),
                    favorite: true,
                },
            )
            .unwrap();
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.identity = Some(namespace.clone());
        app.task_metadata_store = Some(store.clone());
        app.sender
            .send(BackgroundMessage::TaskReminderOperation {
                generation: app.task_reminder_generation,
                namespace,
                task_id: "task-1".to_owned(),
                operation: super::TaskReminderOperationKind::Cancel {
                    remove_metadata: true,
                    feedback: None,
                },
                result: Err(NotificationError::NativeFailure),
            })
            .unwrap();
        app.process_background_messages();

        assert_eq!(
            store.metadata(&identity).unwrap().reminder_at,
            Some(fire_date)
        );
        assert!(store.metadata(&identity).unwrap().favorite);
    }

    #[test]
    fn only_authoritative_task_snapshot_prunes_absent_reminders() {
        let namespace = profile('d');
        let task = task("remote-deleted", "list-1", false);
        let identity = LocalTaskMetadataIdentity::new(namespace.clone(), task.id.clone()).unwrap();
        let fire_date = Utc::now() + chrono::Duration::minutes(10);
        let store = Arc::new(MemoryLocalTaskMetadataStore::default());
        store
            .set(
                &identity,
                LocalTaskMetadata {
                    reminder_at: Some(fire_date),
                    favorite: true,
                },
            )
            .unwrap();
        let center = Rc::new(MemoryNotificationCenter::default());
        let request = task_reminder_request(&namespace, &task, fire_date).unwrap();
        seed_notification(&center, request);
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.identity = Some(namespace.clone());
        app.task_metadata_store = Some(store.clone());
        app.notification_center = center.clone();

        app.start_task_reminder_reconciliation(false);
        app.process_background_messages();
        assert_eq!(
            store.metadata(&identity).unwrap().reminder_at,
            Some(fire_date)
        );
        assert_eq!(app_notification_ids(&center).len(), 1);

        app.start_task_reminder_reconciliation(true);
        app.process_background_messages();
        assert_eq!(
            store.metadata(&identity).unwrap(),
            LocalTaskMetadata::default()
        );
        assert!(app_notification_ids(&center).is_empty());
    }

    #[test]
    fn startup_retries_verified_move_cleanup_without_a_complete_task_snapshot() {
        let namespace = profile('c');
        let source = LocalTaskMetadataIdentity::new(namespace.clone(), "old-task").unwrap();
        let destination = LocalTaskMetadataIdentity::new(namespace.clone(), "new-task").unwrap();
        let migration =
            LocalTaskMetadataMigration::new(source.clone(), destination.clone()).unwrap();
        let store = Arc::new(MemoryLocalTaskMetadataStore::default());
        let reminder = Utc::now() + chrono::Duration::minutes(10);
        store
            .set(
                &source,
                LocalTaskMetadata {
                    reminder_at: Some(reminder),
                    favorite: true,
                },
            )
            .unwrap();
        store.prepare_migration(&source, &destination).unwrap();
        store.record_verified_migration(&migration).unwrap();
        let center = Rc::new(MemoryNotificationCenter::default());
        let old_task = task("old-task", "source-list", false);
        let request = task_reminder_request(&namespace, &old_task, reminder).unwrap();
        seed_notification(&center, request.clone());
        center.mark_delivered(request);
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.identity = Some(namespace.clone());
        app.task_metadata_store = Some(store.clone());
        app.notification_center = center.clone();

        app.start_task_reminder_reconciliation(false);
        app.process_background_messages();

        assert!(app_notification_ids(&center).is_empty());
        assert_eq!(notification_center_status(&center).delivered_count, 0);
        assert_eq!(
            store.metadata(&source).unwrap(),
            LocalTaskMetadata::default()
        );
        assert!(store.metadata(&destination).unwrap().favorite);
        assert!(
            store
                .pending_verified_migrations(&namespace)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn task_reminder_reconciliation_schedules_exact_tasks_without_prompting_or_pruning_failed_reads()
     {
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let namespace = profile('e');
        let task = task("task-5", "list-1", false);
        let identity = LocalTaskMetadataIdentity::new(namespace.clone(), task.id.clone()).unwrap();
        let fire_date = Utc::now() + chrono::Duration::minutes(10);
        let store = Arc::new(MemoryLocalTaskMetadataStore::default());
        store
            .set(
                &identity,
                LocalTaskMetadata {
                    reminder_at: Some(fire_date),
                    favorite: false,
                },
            )
            .unwrap();
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_authorization(NotificationAuthorization::Authorized);
        app.identity = Some(namespace.clone());
        app.task_metadata_store = Some(store);
        app.notification_center = center.clone();
        app.task_reminder_generation = 7;
        app.sender
            .send(BackgroundMessage::TaskReminderReconcileRead {
                generation: 7,
                namespace: namespace.clone(),
                authorization: NotificationAuthorization::Authorized,
                observations: HashMap::from([(
                    task.selection_identity(),
                    TaskReminderObservation::Present(Box::new(task.clone())),
                )]),
            })
            .unwrap();
        app.process_background_messages();
        let identifier = scoped_task_reminder_identifier(&namespace, &task.id).unwrap();
        assert!(app_notification_ids(&center).contains(&identifier));

        app.sender
            .send(BackgroundMessage::TaskReminderReconcileRead {
                generation: 7,
                namespace: namespace.clone(),
                authorization: NotificationAuthorization::Authorized,
                observations: HashMap::from([(
                    task.selection_identity(),
                    TaskReminderObservation::Failed,
                )]),
            })
            .unwrap();
        app.process_background_messages();
        assert!(app_notification_ids(&center).contains(&identifier));

        let (mut no_prompt_app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let no_prompt_center = Rc::new(MemoryNotificationCenter::default());
        no_prompt_center.set_permission_request_result(true);
        no_prompt_app.identity = Some(namespace.clone());
        no_prompt_app.notification_center = no_prompt_center.clone();
        no_prompt_app.task_reminder_generation = 3;
        no_prompt_app
            .sender
            .send(BackgroundMessage::TaskReminderStatus {
                generation: 3,
                namespace: namespace.clone(),
                task: Box::new(task.clone()),
                request: task_reminder_request(&namespace, &task, fire_date).unwrap(),
                permission_request_attempted: true,
                allow_permission_request: false,
                result: Ok(NotificationStatus {
                    authorization: NotificationAuthorization::NotDetermined,
                    ..NotificationStatus::default()
                }),
            })
            .unwrap();
        no_prompt_app.process_background_messages();
        assert_eq!(
            notification_center_status(&no_prompt_center).authorization,
            NotificationAuthorization::NotDetermined
        );
    }

    #[test]
    fn stale_task_reminder_generation_cannot_schedule_after_newer_state() {
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let namespace = profile('8');
        let task = task("task-6", "list-1", false);
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_authorization(NotificationAuthorization::Authorized);
        app.identity = Some(namespace.clone());
        app.notification_center = center.clone();
        app.task_reminder_generation = 2;
        app.sender
            .send(BackgroundMessage::TaskReminderStatus {
                generation: 1,
                namespace: namespace.clone(),
                task: Box::new(task.clone()),
                request: task_reminder_request(
                    &namespace,
                    &task,
                    Utc::now() + chrono::Duration::minutes(10),
                )
                .unwrap(),
                permission_request_attempted: true,
                allow_permission_request: false,
                result: Ok(NotificationStatus {
                    authorization: NotificationAuthorization::Authorized,
                    ..NotificationStatus::default()
                }),
            })
            .unwrap();

        app.process_background_messages();

        assert!(app_notification_ids(&center).is_empty());
    }

    #[test]
    fn task_favorite_store_failure_does_not_change_ui_state() {
        struct FailingFavoriteWriteStore;

        impl LocalTaskMetadataStoring for FailingFavoriteWriteStore {
            fn metadata(
                &self,
                _identity: &LocalTaskMetadataIdentity,
            ) -> Result<LocalTaskMetadata, LocalTaskMetadataError> {
                Ok(LocalTaskMetadata::default())
            }

            fn reminder_task_ids(
                &self,
                _profile_namespace: &str,
            ) -> Result<HashSet<LocalTaskMetadataIdentity>, LocalTaskMetadataError> {
                Ok(HashSet::new())
            }

            fn set(
                &self,
                _identity: &LocalTaskMetadataIdentity,
                _metadata: LocalTaskMetadata,
            ) -> Result<(), LocalTaskMetadataError> {
                Err(LocalTaskMetadataError)
            }

            fn remove(
                &self,
                _identity: &LocalTaskMetadataIdentity,
            ) -> Result<(), LocalTaskMetadataError> {
                Ok(())
            }
        }

        let namespace = profile('c');
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.tasks.push(task("task-1", "list-1", false));
        let mut product_ui = ProductUiState::default();
        let selection = TaskSelectionIdentity {
            task_list_id: "list-1".to_owned(),
            task_id: "task-1".to_owned(),
        };
        assert_eq!(
            update_task_favorite(
                &mut product_ui,
                &snapshot,
                Some(&namespace),
                Some(&FailingFavoriteWriteStore),
                &selection,
                true,
            ),
            Err(FavoriteUpdateError::MetadataStore)
        );
        assert!(!product_ui.is_task_favorite("task-1"));
    }

    fn all_day_event(id: &str, calendar_id: &str, summary: &str) -> CalendarEvent {
        CalendarEvent::from_api_json(
            &format!(
                r#"{{"id":"{id}","summary":"{summary}","start":{{"date":"2026-03-19"}},"end":{{"date":"2026-03-20"}}}}"#
            ),
            calendar_id,
        )
        .unwrap()
    }

    #[test]
    fn event_details_use_the_event_timezone_for_timed_values() {
        let value = EventTime {
            raw_value: "2026-03-19T13:07:45Z".to_owned(),
            instant: Some(DateTime::parse_from_rfc3339("2026-03-19T13:07:45Z").unwrap()),
            date_only: None,
            time_zone_id: Some("Europe/Moscow".to_owned()),
        };
        let fallback: Tz = "America/Los_Angeles".parse().unwrap();
        assert!(event_time_text(&value, fallback).starts_with("2026-03-19 16:07"));
    }

    #[test]
    fn event_details_keep_all_day_values_date_only() {
        let value = EventTime {
            raw_value: "2026-03-19".to_owned(),
            instant: None,
            date_only: Some(DateOnly::parse("2026-03-19").unwrap()),
            time_zone_id: Some("Europe/Moscow".to_owned()),
        };
        assert_eq!(event_time_text(&value, chrono_tz::UTC), "2026-03-19");
    }

    #[test]
    fn verified_task_write_updates_only_the_matching_composite_identity() {
        let same_id_elsewhere = task("same", "other-list", false);
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.tasks = vec![
            task("same", "target-list", false),
            same_id_elsewhere.clone(),
        ];
        let identity = TaskSelectionIdentity {
            task_list_id: "target-list".to_owned(),
            task_id: "same".to_owned(),
        };

        let updated = apply_user_mutation_result(
            MutationAction::TaskCompletion,
            &GoogleMutationResult::TaskVerified(task("same", "target-list", true)),
            &MutationExpectation::TaskCompletion(TaskCompletionExpectation {
                identity: identity.clone(),
                completed: true,
            }),
            &snapshot,
        )
        .unwrap();

        assert_eq!(
            updated.tasks,
            vec![task("same", "target-list", true), same_id_elsewhere]
        );
        assert!(
            apply_user_mutation_result(
                MutationAction::TaskCompletion,
                &GoogleMutationResult::TaskVerified(task("same", "target-list", false)),
                &MutationExpectation::TaskCompletion(TaskCompletionExpectation {
                    identity: identity.clone(),
                    completed: true,
                }),
                &snapshot,
            )
            .is_none()
        );
        assert!(
            apply_user_mutation_result(
                MutationAction::TaskCompletion,
                &GoogleMutationResult::ResourceDeleted,
                &MutationExpectation::TaskCompletion(TaskCompletionExpectation {
                    identity: identity.clone(),
                    completed: true,
                }),
                &snapshot,
            )
            .is_none()
        );
    }

    #[test]
    fn verified_event_creation_uses_the_cache_aware_reducer() {
        let snapshot = WorkspaceSnapshot::empty();
        let event = CalendarEvent::from_api_json(
            r#"{"id":"created","summary":"Review","start":{"date":"2026-03-19"},"end":{"date":"2026-03-20"}}"#,
            "primary",
        )
        .unwrap();
        let expected = EventSaveExpectation {
            identity: None,
            calendar_id: "primary".to_owned(),
            summary: "Review".to_owned(),
            start: EventTimeDraft::AllDay(DateOnly::parse("2026-03-19").unwrap()),
            end: EventTimeDraft::AllDay(DateOnly::parse("2026-03-20").unwrap()),
            local_reminder_at: None,
        };

        let updated = apply_user_mutation_result(
            MutationAction::EventCreation,
            &GoogleMutationResult::EventVerified(event.clone()),
            &MutationExpectation::EventSave(expected),
            &snapshot,
        )
        .unwrap();

        assert_eq!(updated.events, vec![event]);
        assert!(apply_user_mutation_result(
            MutationAction::TaskCompletion,
            &GoogleMutationResult::EventVerified(
                CalendarEvent::from_api_json(
                    r#"{"id":"wrong","summary":"Wrong action","start":{"date":"2026-03-19"},"end":{"date":"2026-03-20"}}"#,
                    "primary",
                )
                .unwrap(),
            ),
            &MutationExpectation::TaskCompletion(TaskCompletionExpectation {
                identity: TaskSelectionIdentity {
                    task_list_id: "target-list".to_owned(),
                    task_id: "same".to_owned(),
                },
                completed: true,
            }),
            &snapshot,
        )
        .is_none());
    }

    #[test]
    fn task_save_recovery_requires_exact_fields_and_composite_identity() {
        let expected = TaskSaveExpectation {
            identity: Some(TaskSelectionIdentity {
                task_list_id: "target-list".to_owned(),
                task_id: "same".to_owned(),
            }),
            task_list_id: "target-list".to_owned(),
            title: "target-list task".to_owned(),
            notes: "".to_owned(),
            due: None,
            local_reminder_at: None,
        };

        assert!(task_matches_save_expectation(
            &task("same", "target-list", false),
            &expected
        ));
        assert!(!task_matches_save_expectation(
            &task("same", "other-list", false),
            &expected
        ));
        let mut changed_title = task("same", "target-list", false);
        changed_title.title = "Different".to_owned();
        assert!(!task_matches_save_expectation(&changed_title, &expected));
    }

    #[test]
    fn task_edit_form_explicitly_clears_blank_notes_and_missing_due() {
        let patch = task_patch_from_form(TaskFormData {
            title: "Updated".to_owned(),
            notes: None,
            due: None,
            local_reminder_at: Some(Utc::now() + chrono::Duration::minutes(10)),
        });

        assert_eq!(patch.title.as_deref(), Some("Updated"));
        assert_eq!(patch.notes.as_deref(), Some(""));
        assert!(matches!(patch.due, MutationDraftValue::Clear));

        let due = DateOnly::parse("2026-03-19").unwrap();
        let patch = task_patch_from_form(TaskFormData {
            title: "Updated".to_owned(),
            notes: Some("Keep this note".to_owned()),
            due: Some(due),
            local_reminder_at: None,
        });
        assert_eq!(patch.notes.as_deref(), Some("Keep this note"));
        assert!(matches!(patch.due, MutationDraftValue::Set(value) if value == due));
    }

    #[test]
    fn confirmed_task_delete_reduces_by_composite_identity() {
        let delete_identity = TaskSelectionIdentity {
            task_list_id: "target-list".to_owned(),
            task_id: "same".to_owned(),
        };
        let unrelated = task("same", "other-list", false);
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.tasks = vec![task("same", "target-list", false), unrelated.clone()];

        let updated = apply_user_mutation_result(
            MutationAction::TaskDeletion,
            &GoogleMutationResult::ResourceDeleted,
            &MutationExpectation::TaskDelete(delete_identity.clone()),
            &snapshot,
        )
        .unwrap();

        assert_eq!(updated.tasks, vec![unrelated]);
    }

    #[test]
    fn task_reorder_in_date_mode_accepts_equal_deadlines_only() {
        let mut first = positioned_task("first", "list-a", "001");
        let mut moving = positioned_task("moving", "list-a", "003");
        let mut another_date = positioned_task("other", "list-a", "002");
        let undated = positioned_task("undated", "list-a", "004");
        first.due = Some(DateOnly::parse("2026-03-19").unwrap());
        moving.due = first.due;
        another_date.due = Some(DateOnly::parse("2026-03-20").unwrap());
        let tasks = [
            first.clone(),
            another_date.clone(),
            moving.clone(),
            undated.clone(),
        ];
        assert!(matches!(
            reorder_previous_sibling(&moving, &first, &tasks, TaskSortMode::Date, false),
            Some(None)
        ));
        assert_eq!(
            reorder_previous_sibling(&first, &moving, &tasks, TaskSortMode::Date, true),
            Some(Some(moving.clone()))
        );
        assert!(
            reorder_previous_sibling(&first, &another_date, &tasks, TaskSortMode::Date, true)
                .is_none()
        );
        assert!(
            reorder_previous_sibling(&moving, &another_date, &tasks, TaskSortMode::Date, false)
                .is_none()
        );
        assert!(
            reorder_previous_sibling(&moving, &undated, &tasks, TaskSortMode::Date, false)
                .is_none()
        );
        assert!(
            reorder_previous_sibling(&moving, &first, &tasks, TaskSortMode::Title, false).is_none()
        );
        assert!(
            reorder_previous_sibling(&moving, &another_date, &tasks, TaskSortMode::Manual, false)
                .is_some()
        );

        let undated_second = positioned_task("undated-second", "list-a", "005");
        let mut tasks = tasks.to_vec();
        tasks.push(undated_second.clone());
        assert!(
            reorder_previous_sibling(&undated_second, &undated, &tasks, TaskSortMode::Date, false)
                .is_some()
        );
    }

    #[test]
    fn task_reorder_computes_predecessor_and_reduces_only_matching_identity() {
        let moving = positioned_task("same", "list-a", "002");
        let first = positioned_task("first", "list-a", "001");
        let last = positioned_task("last", "list-a", "003");
        let unrelated = positioned_task("same", "list-b", "001");
        let tasks = vec![
            moving.clone(),
            first.clone(),
            last.clone(),
            unrelated.clone(),
        ];
        let before_first =
            reorder_previous_sibling(&moving, &first, &tasks, TaskSortMode::Manual, false).unwrap();
        assert!(before_first.is_none());
        let before_last =
            reorder_previous_sibling(&moving, &last, &tasks, TaskSortMode::Manual, false).unwrap();
        assert_eq!(
            before_last.as_ref().map(|task| task.id.as_str()),
            Some("first")
        );

        let identity = moving.selection_identity();
        let mut reordered = moving.clone();
        reordered.position = Some("000".to_owned());
        let updated = apply_user_mutation_result(
            MutationAction::TaskReorder,
            &GoogleMutationResult::TaskVerified(reordered.clone()),
            &MutationExpectation::TaskReorder(TaskReorderExpectation {
                identity: identity.clone(),
                previous_sibling_id: Some("first".to_owned()),
            }),
            &WorkspaceSnapshot {
                tasks: tasks.clone(),
                ..WorkspaceSnapshot::empty()
            },
        )
        .unwrap();
        assert!(updated.tasks.contains(&reordered));
        assert!(updated.tasks.contains(&unrelated));
        assert!(
            apply_user_mutation_result(
                MutationAction::TaskReorder,
                &GoogleMutationResult::TaskVerified(unrelated.clone()),
                &MutationExpectation::TaskReorder(TaskReorderExpectation {
                    identity,
                    previous_sibling_id: Some("first".to_owned()),
                }),
                &WorkspaceSnapshot {
                    tasks,
                    ..WorkspaceSnapshot::empty()
                },
            )
            .is_none()
        );
    }

    #[test]
    fn task_move_uses_source_and_destination_composite_ids_for_success_and_recovery() {
        let source = task("same", "source-list", false);
        let unrelated_same_id = task("same", "other-list", false);
        let mut moved = source.clone();
        moved.task_list_id = "destination-list".to_owned();
        let expectation = TaskMoveExpectation {
            source: source.selection_identity(),
            destination_task_list_id: "destination-list".to_owned(),
            source_task: source.clone(),
        };
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.task_lists = vec![task_list("destination-list", "Destination")];
        snapshot.tasks = vec![source.clone(), unrelated_same_id.clone()];
        assert_eq!(
            task_move_source(&source.selection_identity(), "destination-list", &snapshot),
            Some(source.clone())
        );
        let mut destination_collision = snapshot.clone();
        destination_collision
            .tasks
            .push(task("same", "destination-list", false));
        assert!(
            task_move_source(
                &source.selection_identity(),
                "destination-list",
                &destination_collision
            )
            .is_none()
        );

        let updated = apply_user_mutation_result(
            MutationAction::TaskMove,
            &GoogleMutationResult::TaskVerified(moved.clone()),
            &MutationExpectation::TaskMove(TaskMoveExpectation {
                source: expectation.source.clone(),
                destination_task_list_id: expectation.destination_task_list_id.clone(),
                source_task: expectation.source_task.clone(),
            }),
            &snapshot,
        )
        .unwrap();
        assert!(!updated.tasks.contains(&source));
        assert!(updated.tasks.contains(&moved));
        assert!(updated.tasks.contains(&unrelated_same_id));
        let wrong_destination = task("same", "other-list", false);
        assert!(
            apply_user_mutation_result(
                MutationAction::TaskMove,
                &GoogleMutationResult::TaskVerified(wrong_destination),
                &MutationExpectation::TaskMove(TaskMoveExpectation {
                    source: expectation.source.clone(),
                    destination_task_list_id: expectation.destination_task_list_id.clone(),
                    source_task: expectation.source_task.clone(),
                }),
                &snapshot,
            )
            .is_none()
        );

        let recovered = recover_task_ordering_result(
            Some(GoogleOperation::TaskMove),
            Some((
                MutationAction::TaskMove,
                MutationExpectation::TaskMove(expectation),
            )),
            Some(&GoogleMutationResult::TaskVerified(moved.clone())),
            &snapshot,
        )
        .unwrap();
        assert!(!recovered.snapshot.tasks.contains(&source));
        assert!(recovered.snapshot.tasks.contains(&moved));
        assert!(recovered.snapshot.tasks.contains(&unrelated_same_id));
        assert_eq!(recovered.move_source.unwrap().task_list_id, "source-list");
    }

    #[test]
    fn task_move_recovery_infers_only_an_unambiguous_source_and_metadata_merges() {
        let source = task("same", "source-list", false);
        let unrelated_same_id = task("same", "other-list", false);
        let mut moved = source.clone();
        moved.task_list_id = "destination-list".to_owned();
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.tasks = vec![source.clone(), unrelated_same_id.clone()];

        let recovered = recover_task_ordering_result(
            Some(GoogleOperation::TaskMove),
            None,
            Some(&GoogleMutationResult::TaskVerified(moved.clone())),
            &snapshot,
        )
        .unwrap();
        assert!(!recovered.snapshot.tasks.contains(&source));
        assert!(recovered.snapshot.tasks.contains(&moved));
        assert!(recovered.snapshot.tasks.contains(&unrelated_same_id));

        let mut ambiguous = source.clone();
        ambiguous.task_list_id = "second-source".to_owned();
        let ambiguous_snapshot = WorkspaceSnapshot {
            tasks: vec![source, ambiguous],
            ..WorkspaceSnapshot::empty()
        };
        assert!(
            recover_task_ordering_result(
                Some(GoogleOperation::TaskMove),
                None,
                Some(&GoogleMutationResult::TaskVerified(moved)),
                &ambiguous_snapshot,
            )
            .is_none()
        );

        let store = MemoryLocalTaskMetadataStore::default();
        let namespace = profile('d');
        let source_metadata = LocalTaskMetadataIdentity::new(namespace.clone(), "old-id").unwrap();
        let destination_metadata =
            LocalTaskMetadataIdentity::new(namespace.clone(), "new-id").unwrap();
        let reminder_at = DateTime::parse_from_rfc3339("2026-12-10T09:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let destination_reminder = DateTime::parse_from_rfc3339("2026-12-11T09:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        store
            .set(
                &source_metadata,
                LocalTaskMetadata {
                    reminder_at: Some(reminder_at),
                    favorite: true,
                },
            )
            .unwrap();
        store
            .set(
                &destination_metadata,
                LocalTaskMetadata {
                    reminder_at: Some(destination_reminder),
                    favorite: false,
                },
            )
            .unwrap();
        let renamed_move = task("new-id", "destination-list", false);
        let source_identity = TaskSelectionIdentity {
            task_list_id: "source-list".to_owned(),
            task_id: "old-id".to_owned(),
        };
        prepare_task_move_metadata(
            Some(&namespace),
            Some(&store),
            &source_identity,
            &renamed_move,
        )
        .unwrap();
        let destination = store.metadata(&destination_metadata).unwrap();
        assert_eq!(destination.reminder_at, Some(destination_reminder));
        assert!(destination.favorite);
        assert_eq!(
            store.metadata(&source_metadata).unwrap().reminder_at,
            Some(reminder_at)
        );
    }

    #[test]
    fn task_move_recovery_context_handles_server_changed_id_without_guessing() {
        let source = task("old-id", "source-list", false);
        let mut destination = source.clone();
        destination.id = "new-id".to_owned();
        destination.task_list_id = "destination-list".to_owned();
        let snapshot = WorkspaceSnapshot {
            task_lists: vec![task_list("destination-list", "Destination")],
            tasks: vec![source.clone()],
            ..WorkspaceSnapshot::empty()
        };
        let context = VerifiedTaskMove {
            source: source.selection_identity(),
            destination: destination.clone(),
        };

        let expectation = task_move_expectation_from_verified_context(&context, &snapshot).unwrap();
        let recovered = recover_task_ordering_result(
            Some(GoogleOperation::TaskMove),
            Some((
                MutationAction::TaskMove,
                MutationExpectation::TaskMove(expectation.clone()),
            )),
            Some(&GoogleMutationResult::TaskVerified(destination.clone())),
            &snapshot,
        )
        .unwrap();
        assert!(!recovered.snapshot.tasks.contains(&source));
        assert!(recovered.snapshot.tasks.contains(&destination));
        assert_eq!(recovered.move_source, Some(source.selection_identity()));

        assert!(
            recover_task_ordering_result(
                Some(GoogleOperation::TaskMove),
                None,
                Some(&GoogleMutationResult::TaskVerified(destination.clone())),
                &snapshot,
            )
            .is_none()
        );

        let collision = task("new-id", "destination-list", false);
        let collision_snapshot = WorkspaceSnapshot {
            tasks: vec![source],
            ..snapshot.clone()
        };
        let mut collision_snapshot = collision_snapshot;
        collision_snapshot.tasks.push(collision);
        assert!(
            task_move_expectation_from_verified_context(&context, &collision_snapshot).is_none()
        );
    }

    #[test]
    fn event_edit_recovery_requires_calendar_identity_and_exact_dates() {
        let identity = CalendarEventIdentity {
            calendar_id: "primary".to_owned(),
            event_id: "same".to_owned(),
        };
        let expected = EventSaveExpectation {
            identity: Some(identity),
            calendar_id: "primary".to_owned(),
            summary: "Updated".to_owned(),
            start: EventTimeDraft::AllDay(DateOnly::parse("2026-03-19").unwrap()),
            end: EventTimeDraft::AllDay(DateOnly::parse("2026-03-20").unwrap()),
            local_reminder_at: None,
        };
        let matching = all_day_event("same", "primary", "Updated");
        assert!(event_matches_save_expectation(&matching, &expected));
        assert!(!event_matches_save_expectation(
            &all_day_event("same", "secondary", "Updated"),
            &expected
        ));
        assert!(!event_matches_save_expectation(
            &all_day_event("different", "primary", "Updated"),
            &expected
        ));
        assert!(!event_matches_save_expectation(
            &all_day_event("same", "primary", "Other title"),
            &expected
        ));
    }

    #[test]
    fn event_mutation_reduces_only_the_verified_composite_identity() {
        let identity = CalendarEventIdentity {
            calendar_id: "primary".to_owned(),
            event_id: "same".to_owned(),
        };
        let edited = all_day_event("same", "primary", "Updated");
        let expected = EventSaveExpectation {
            identity: Some(identity.clone()),
            calendar_id: "primary".to_owned(),
            summary: "Updated".to_owned(),
            start: EventTimeDraft::AllDay(DateOnly::parse("2026-03-19").unwrap()),
            end: EventTimeDraft::AllDay(DateOnly::parse("2026-03-20").unwrap()),
            local_reminder_at: None,
        };
        let elsewhere = all_day_event("same", "secondary", "Keep this event");
        let original = all_day_event("same", "primary", "Before edit");
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.events = vec![original, elsewhere.clone()];

        let updated = apply_user_mutation_result(
            MutationAction::EventEdit,
            &GoogleMutationResult::EventVerified(edited.clone()),
            &MutationExpectation::EventSave(expected),
            &snapshot,
        )
        .unwrap();
        assert_eq!(updated.events, vec![edited, elsewhere.clone()]);

        let deleted = apply_user_mutation_result(
            MutationAction::EventDeletion,
            &GoogleMutationResult::ResourceDeleted,
            &MutationExpectation::EventDelete(identity),
            &updated,
        )
        .unwrap();
        assert_eq!(deleted.events, vec![elsewhere]);
    }

    #[test]
    fn event_edit_patch_preserves_location_and_only_updates_form_fields() {
        let patch = event_patch_from_form(EventDraft {
            summary: "Updated title".to_owned(),
            location: None,
            start: EventTimeDraft::AllDay(DateOnly::parse("2026-03-19").unwrap()),
            end: EventTimeDraft::AllDay(DateOnly::parse("2026-03-20").unwrap()),
        });
        assert_eq!(patch.summary.as_deref(), Some("Updated title"));
        assert!(patch.location.is_none());
        assert!(matches!(patch.start, Some(EventTimeDraft::AllDay(_))));
        assert!(matches!(patch.end, Some(EventTimeDraft::AllDay(_))));
    }

    #[test]
    fn task_list_write_requires_exact_id_and_title_then_updates_snapshot() {
        let expected = TaskListSaveExpectation {
            identity: Some("list-1".to_owned()),
            title: "Home tasks".to_owned(),
        };
        let verified = task_list("list-1", "Home tasks");
        assert!(task_list_matches_save_expectation(&verified, &expected));
        assert!(!task_list_matches_save_expectation(
            &task_list("other-list", "Home tasks"),
            &expected
        ));
        assert!(!task_list_matches_save_expectation(
            &task_list("list-1", "Wrong title"),
            &expected
        ));

        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.task_lists = vec![task_list("list-1", "Home")];
        let updated = apply_user_mutation_result(
            MutationAction::TaskListEdit,
            &GoogleMutationResult::TaskListVerified(verified.clone()),
            &MutationExpectation::TaskListSave(expected),
            &snapshot,
        )
        .unwrap();
        assert_eq!(updated.task_lists, vec![verified]);
    }

    #[test]
    fn task_list_recovery_accepts_only_the_expected_resource_and_title() {
        let expected = TaskListSaveExpectation {
            identity: Some("list-1".to_owned()),
            title: "Home tasks".to_owned(),
        };
        assert_eq!(
            task_list_save_recovery_result(
                &expected,
                &GoogleMutationResult::TaskListVerified(task_list("list-1", "Home tasks")),
            ),
            Some("list-1".to_owned())
        );
        assert_eq!(
            task_list_save_recovery_result(
                &expected,
                &GoogleMutationResult::TaskListVerified(task_list("other-list", "Home tasks")),
            ),
            None
        );
        assert_eq!(
            task_list_save_recovery_result(
                &expected,
                &GoogleMutationResult::TaskListVerified(task_list("list-1", "Wrong title")),
            ),
            None
        );
        assert_eq!(
            task_list_delete_recovery_result("list-1", &GoogleMutationResult::ResourceDeleted),
            Some("list-1".to_owned())
        );
        assert_eq!(
            task_list_delete_recovery_result(
                "list-1",
                &GoogleMutationResult::TaskListVerified(task_list("list-1", "Home")),
            ),
            None
        );
    }

    #[test]
    fn task_list_delete_removes_only_the_selected_board_and_its_tasks() {
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.task_lists = vec![task_list("list-1", "Home"), task_list("list-2", "Work")];
        snapshot.tasks = vec![task("same", "list-1", false), task("same", "list-2", false)];

        let updated = apply_user_mutation_result(
            MutationAction::TaskListDeletion,
            &GoogleMutationResult::ResourceDeleted,
            &MutationExpectation::TaskListDelete("list-1".to_owned()),
            &snapshot,
        )
        .unwrap();

        assert_eq!(updated.task_lists, vec![task_list("list-2", "Work")]);
        assert_eq!(updated.tasks, vec![task("same", "list-2", false)]);
    }

    #[derive(Default)]
    struct SyntheticMutationClock;

    impl RunnerClock for SyntheticMutationClock {
        fn monotonic_now(&self) -> Instant {
            Instant::now()
        }

        fn wall_now(&self) -> SystemTime {
            UNIX_EPOCH + Duration::from_secs(1_800_000_000)
        }

        fn sleep(&self, _duration: Duration) {}
    }

    enum SyntheticMutationPlan {
        Response(ProcessResult),
        Error(GoogleRunnerError),
    }

    struct SyntheticMutationExecutor {
        plans: Mutex<VecDeque<SyntheticMutationPlan>>,
        operations: Mutex<Vec<GoogleOperation>>,
        event_patch_body: Mutex<Option<Value>>,
    }

    struct SyntheticGwsProcess {
        responses: Mutex<VecDeque<ProcessResult>>,
        arguments: Mutex<Vec<Vec<String>>>,
    }

    impl GwsProcessLaunching for SyntheticGwsProcess {
        fn launch(
            &self,
            _executable: &std::path::Path,
            arguments: &[String],
            _timeout: Duration,
            _stdout_limit: usize,
            _stderr_limit: usize,
            cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<ProcessResult, GwsProcessFailure> {
            assert!(cancellation.is_none());
            self.arguments.lock().unwrap().push(arguments.to_vec());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(GwsProcessFailure::Unavailable)
        }
    }

    impl SyntheticMutationExecutor {
        fn new(plans: impl IntoIterator<Item = SyntheticMutationPlan>) -> Self {
            Self {
                plans: Mutex::new(plans.into_iter().collect()),
                operations: Mutex::new(Vec::new()),
                event_patch_body: Mutex::new(None),
            }
        }

        fn operations(&self) -> Vec<GoogleOperation> {
            self.operations.lock().unwrap().clone()
        }
    }

    impl GoogleRequestExecutor for SyntheticMutationExecutor {
        fn execute(
            &self,
            request: &GoogleRequest,
            _timeout: Duration,
            _output_limit: usize,
            cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<ProcessResult, GoogleRunnerError> {
            assert!(cancellation.is_none());
            let built = GoogleRequestBuilder::build(request).map_err(GoogleRunnerError::Request)?;
            if request.operation() == GoogleOperation::EventPatch {
                *self.event_patch_body.lock().unwrap() = built
                    .body
                    .map(|body| serde_json::from_slice(&body).unwrap());
            }
            self.operations.lock().unwrap().push(request.operation());
            match self
                .plans
                .lock()
                .unwrap()
                .pop_front()
                .expect("synthetic response exists")
            {
                SyntheticMutationPlan::Response(response) => Ok(response),
                SyntheticMutationPlan::Error(error) => Err(error),
            }
        }
    }

    fn synthetic_response(value: Value) -> SyntheticMutationPlan {
        SyntheticMutationPlan::Response(ProcessResult {
            exit_code: 0,
            stdout: serde_json::to_vec(&value).unwrap(),
            stderr: Vec::new(),
        })
    }

    fn synthetic_status(status: u16) -> SyntheticMutationPlan {
        SyntheticMutationPlan::Response(ProcessResult {
            exit_code: 1,
            stdout: Vec::new(),
            stderr: serde_json::to_vec(&json!({"error":{"code":status}})).unwrap(),
        })
    }

    fn synthetic_event(id: &str, title: &str) -> Value {
        json!({
            "id":id,
            "summary":title,
            "start":{"dateTime":"2026-03-08T09:00:00-08:00","timeZone":"America/Los_Angeles"},
            "end":{"dateTime":"2026-03-08T10:00:00-08:00","timeZone":"America/Los_Angeles"}
        })
    }

    fn synthetic_service<'a>(
        executor: &'a SyntheticMutationExecutor,
        clock: &'a SyntheticMutationClock,
        journal: &'a MemoryMutationJournalStore,
    ) -> GoogleMutationService<'a> {
        GoogleMutationService::new(executor, clock, journal, profile('a')).unwrap()
    }

    #[test]
    fn exact_event_reminder_read_uses_composite_google_get() {
        let executor = SyntheticMutationExecutor::new([synthetic_response(json!({
            "id":"event-1",
            "summary":"Exact event",
            "start":{"dateTime":"2026-03-19T13:00:00Z"},
            "end":{"dateTime":"2026-03-19T14:00:00Z"}
        }))]);
        let identity = CalendarEventIdentity {
            calendar_id: "calendar-1".to_owned(),
            event_id: "event-1".to_owned(),
        };

        let event = read_exact_event_with_executor(&executor, &identity).unwrap();

        assert_eq!(event.identity(), identity);
        assert_eq!(executor.operations(), [GoogleOperation::EventGet]);
    }

    #[test]
    fn exact_task_reminder_read_uses_composite_google_get() {
        let executor = SyntheticMutationExecutor::new([synthetic_response(json!({
            "id":"task-1",
            "title":"Exact task",
            "status":"needsAction"
        }))]);
        let identity = TaskSelectionIdentity {
            task_list_id: "list-1".to_owned(),
            task_id: "task-1".to_owned(),
        };

        let value = read_exact_task_with_executor(&executor, &identity).unwrap();

        assert_eq!(value.selection_identity(), identity);
        assert_eq!(executor.operations(), [GoogleOperation::TaskGet]);
    }

    #[test]
    fn task_reminder_identifier_is_profile_scoped_and_demo_is_rejected() {
        let first = scoped_task_reminder_identifier(&profile('a'), "task-1").unwrap();
        let second = scoped_task_reminder_identifier(&profile('b'), "task-1").unwrap();
        assert_ne!(first, second);
        assert!(first.starts_with(&format!(
            "{}{}.",
            crate::macos_notifications::REST_NOTIFICATION_PREFIX,
            profile('a')
        )));
        assert!(scoped_task_reminder_identifier("demo", "task-1").is_err());
        assert!(scoped_task_reminder_identifier("gws", "task-1").is_err());
    }

    #[test]
    fn task_reminder_request_contains_local_profile_identity_only() {
        let task = task("task-1", "list-1", false);
        let fire_date = Utc::now() + chrono::Duration::minutes(10);
        let request = task_reminder_request(&profile('a'), &task, fire_date).unwrap();

        assert_eq!(request.fire_date, fire_date);
        assert_eq!(request.metadata.get("kind").unwrap(), "task-reminder");
        assert_eq!(request.metadata.get("resourceID").unwrap(), "task-1");
        assert_eq!(request.metadata.get("taskListID").unwrap(), "list-1");
        assert_eq!(
            request.metadata.get("workspaceContext").unwrap(),
            &profile('a')
        );
    }

    #[test]
    fn task_reminder_request_records_the_selected_transport() {
        let task = task("task-1", "list-1", false);
        let fire_date = Utc::now() + chrono::Duration::minutes(10);
        let request = task_reminder_request_for_transport(
            &profile('a'),
            &task,
            fire_date,
            GoogleTransportKind::Gws,
        )
        .unwrap();

        assert_eq!(request.metadata.get("transport").unwrap(), "gws");
    }

    #[test]
    fn transport_switch_detects_legacy_and_profile_pending_journals() {
        let home = std::env::temp_dir().join(format!(
            "g-calendar-transport-gate-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(!super::any_pending_google_mutation_journal_may_exist(Some(
            &home
        )));
        assert!(super::legacy_mutation_journal_may_exist_at(None));
        assert!(!super::legacy_mutation_journal_may_exist_at(Some(&home)));

        let rest_journal = home.join(
            "Library/Application Support/g-calendar/rest/profile-a/pending-verification.json",
        );
        std::fs::create_dir_all(rest_journal.parent().unwrap()).unwrap();
        std::fs::write(&rest_journal, b"synthetic pending journal").unwrap();
        assert!(super::any_pending_google_mutation_journal_may_exist(Some(
            &home
        )));

        std::fs::remove_file(rest_journal).unwrap();
        let legacy_journal =
            home.join("Library/Application Support/g-calendar/pending-verification.json");
        std::fs::write(&legacy_journal, b"synthetic legacy journal").unwrap();
        assert!(super::legacy_mutation_journal_may_exist_at(Some(&home)));
        assert!(super::any_pending_google_mutation_journal_may_exist(Some(
            &home
        )));

        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn reminder_only_task_form_does_not_require_google_body_changes() {
        let current = task("task-1", "list-1", false);
        let expected = TaskSaveExpectation {
            identity: Some(current.selection_identity()),
            task_list_id: current.task_list_id.clone(),
            title: current.title.clone(),
            notes: String::new(),
            due: None,
            local_reminder_at: Some(Utc::now() + chrono::Duration::minutes(10)),
        };
        assert!(task_save_is_local_reminder_only(&current, &expected));
        let mut changed = current;
        changed.title.push('!');
        assert!(!task_save_is_local_reminder_only(&changed, &expected));
    }

    struct UnusedGoogleHttp;

    impl GoogleHttpClient for UnusedGoogleHttp {
        fn send(
            &self,
            _request: &GoogleHttpRequest,
            _output_limit: usize,
            _cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<GoogleHttpResponse, HttpFailure> {
            Err(HttpFailure::Network)
        }
    }

    struct SyntheticEventReadHttp {
        subject: String,
        event: Value,
        requests: Mutex<Vec<(HttpMethod, String)>>,
    }

    struct SyntheticTaskReadHttp {
        subject: String,
        task: Value,
        requests: Mutex<Vec<(HttpMethod, String)>>,
    }

    impl GoogleHttpClient for SyntheticTaskReadHttp {
        fn send(
            &self,
            request: &GoogleHttpRequest,
            _output_limit: usize,
            _cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<GoogleHttpResponse, HttpFailure> {
            self.requests
                .lock()
                .unwrap()
                .push((request.method, request.url.clone()));
            let (status_code, body) = if request.url == "https://oauth2.googleapis.com/token" {
                (
                    200,
                    json!({
                        "access_token":"synthetic-access-token",
                        "token_type":"Bearer",
                        "expires_in":3600
                    }),
                )
            } else if request.url == "https://openidconnect.googleapis.com/v1/userinfo" {
                (200, json!({"sub":self.subject}))
            } else if request.method == HttpMethod::Get
                && request.url.contains("/tasks/v1/lists/")
                && request.url.contains("/tasks/")
            {
                (200, self.task.clone())
            } else {
                (404, json!({"error":{"code":404}}))
            };
            Ok(GoogleHttpResponse {
                status_code,
                headers: BTreeMap::new(),
                body: serde_json::to_vec(&body).unwrap(),
            })
        }
    }

    impl GoogleHttpClient for SyntheticEventReadHttp {
        fn send(
            &self,
            request: &GoogleHttpRequest,
            _output_limit: usize,
            _cancellation: Option<&dyn ReadCancellation>,
        ) -> Result<GoogleHttpResponse, HttpFailure> {
            self.requests
                .lock()
                .unwrap()
                .push((request.method, request.url.clone()));
            let (status_code, body) = if request.url == "https://oauth2.googleapis.com/token" {
                (
                    200,
                    json!({
                        "access_token":"synthetic-access-token",
                        "token_type":"Bearer",
                        "expires_in":3600
                    }),
                )
            } else if request.url == "https://openidconnect.googleapis.com/v1/userinfo" {
                (200, json!({"sub":self.subject}))
            } else if request.method == HttpMethod::Get
                && request.url.contains("/calendars/")
                && request.url.contains("/events/")
            {
                (200, self.event.clone())
            } else {
                (404, json!({"error":{"code":404}}))
            };
            Ok(GoogleHttpResponse {
                status_code,
                headers: BTreeMap::new(),
                body: serde_json::to_vec(&body).unwrap(),
            })
        }
    }

    fn synthetic_calendar_app(
        snapshot: WorkspaceSnapshot,
    ) -> (CalendarApp, std::sync::Arc<MemorySnapshotStore>) {
        let (sender, receiver) = mpsc::channel();
        let snapshot_store = std::sync::Arc::new(MemorySnapshotStore::new(Some(snapshot.clone())));
        let app = CalendarApp {
            demo_mode: false,
            startup_check_pending: false,
            product_ui: ProductUiState::default(),
            app_preferences: crate::ui_preferences::AppPreferences::default(),
            app_preferences_storage: Box::new(
                crate::ui_preferences::MemoryAppPreferencesStorage::default(),
            ),
            #[cfg(target_vendor = "apple")]
            native_updater: None,
            startup_preferences_storage: Box::new(MemoryStartupPreferencesStorage::default()),
            google_transport_preferences: super::GoogleTransportPreferences::default(),
            google_transport_preferences_storage: Box::new(
                MemoryGoogleTransportPreferencesStorage::default(),
            ),
            login_item_service: Box::new(DisabledLoginItemService),
            active_transport: super::GoogleTransportKind::Rest,
            transport_session: None,
            shortcut_preferences_storage: Box::new(MemoryWorkspaceShortcutStorage {
                settings: Arc::new(Mutex::new(WorkspaceShortcutSettings::default())),
                saves: Arc::new(AtomicUsize::new(0)),
                can_save: Arc::new(AtomicBool::new(true)),
            }),
            diagnostics_preferences_storage: Box::new(MemoryDiagnosticsPreferencesStorage {
                enabled: Arc::new(AtomicBool::new(true)),
                saves: Arc::new(AtomicUsize::new(0)),
                can_save: Arc::new(AtomicBool::new(true)),
            }),
            diagnostics: None,
            egui_context: egui::Context::default(),
            snapshot,
            snapshot_store: snapshot_store.clone(),
            snapshot_persistence_available: true,
            task_preferences: crate::task_preferences::TaskWorkspacePreferences::default(),
            task_preferences_store: None,
            notification_preferences: NotificationPreferences::default(),
            notification_preferences_store: None,
            notification_center: std::rc::Rc::new(
                crate::macos_notifications::MemoryNotificationCenter::default(),
            ),
            automatic_notification_generation: 0,
            automatic_notification_refresh_in_flight: false,
            automatic_notification_last_refresh: None,
            automatic_notification_cancellation: None,
            task_metadata_store: None,
            task_reminder_generation: 0,
            event_reminder_store: None,
            event_reminder_generation: 0,
            secrets: std::sync::Arc::new(crate::google_credentials::MemorySecretStore::default()),
            http: std::sync::Arc::new(UnusedGoogleHttp),
            configuration: None,
            importing_oauth_configuration: false,
            credential: None,
            identity: None,
            status: WorkspaceUiStatus::Ready,
            feedback: None,
            selected_resource: None,
            time_zone: chrono_tz::UTC,
            sender,
            receiver,
            generation: 1,
            sign_in_cancellation: None,
            refresh_cancellation: None,
            mutation_recovery_complete: true,
            mutation_recovery_in_progress: false,
            mutation_in_flight: false,
            refresh_after_mutation: false,
            pending_task_save_recovery: None,
            pending_task_completion_recovery: None,
            pending_task_delete_recovery: None,
            pending_completed_task_deletes_recovery: None,
            pending_task_ordering_recovery: None,
            pending_event_save_recovery: None,
            event_move_preview: None,
            pending_event_delete_recovery: None,
            pending_task_list_save_recovery: None,
            pending_task_list_delete_recovery: None,
        };
        (app, snapshot_store)
    }

    #[test]
    fn demo_snapshot_contains_current_synthetic_calendar_events_and_tasks() {
        let now = Utc::now();
        let time_zone = "Europe/Moscow".parse::<Tz>().unwrap();
        let snapshot = demo_workspace_snapshot(now, time_zone);

        assert_eq!(snapshot.fetched_at, now);
        assert_eq!(snapshot.calendars.len(), 1);
        assert_eq!(snapshot.calendars[0].id, "demo-calendar");
        assert_eq!(snapshot.events.len(), 4);
        let fixture = |id| snapshot.events.iter().find(|event| event.id == id).unwrap();
        let overlapping = fixture("demo-overlap-event");
        assert!(overlapping.start.instant < fixture("demo-timed-event").end.instant);
        let boundary = fixture("demo-month-boundary");
        assert_ne!(
            boundary.start.date_only.unwrap().as_naive_date().month(),
            boundary.end.date_only.unwrap().as_naive_date().month(),
        );
        assert!(
            snapshot
                .events
                .iter()
                .all(|event| event.id.starts_with("demo-"))
        );
        assert!(snapshot.events.iter().any(CalendarEvent::is_all_day));
        assert_eq!(snapshot.task_lists.len(), 3);
        assert_eq!(snapshot.task_lists[0].id, "demo-tasks");
        assert_eq!(snapshot.tasks.len(), 5);
        assert!(snapshot.task_lists.iter().all(|list| {
            snapshot
                .tasks
                .iter()
                .any(|task| task.task_list_id == list.id)
        }));
        assert!(
            snapshot
                .tasks
                .iter()
                .all(|task| task.id.starts_with("demo-"))
        );
        assert!(snapshot.tasks.iter().any(|task| task.due.is_none()));
        assert!(snapshot.calendar_coverage.is_some());
    }

    #[test]
    fn read_account_preview_uses_legacy_login_and_does_not_write_it() {
        use crate::google_credentials::{CONFIGURATION_ACCOUNT, CREDENTIAL_ACCOUNT, SecretStoring};

        struct ReadOnlyFakeLogin;
        impl SecretStoring for ReadOnlyFakeLogin {
            fn read(
                &self,
                account: &str,
            ) -> Result<Option<Vec<u8>>, super::GoogleCredentialStoreError> {
                let fixture = match account {
                    CONFIGURATION_ACCOUNT => json!({
                        "clientID": "synthetic.apps.googleusercontent.com",
                    }),
                    CREDENTIAL_ACCOUNT => json!({
                        "clientID": "synthetic.apps.googleusercontent.com",
                        "subject": "synthetic-subject",
                        "refreshToken": "synthetic-refresh",
                    }),
                    _ => panic!("unexpected credential read"),
                };
                Ok(Some(serde_json::to_vec(&fixture).unwrap()))
            }

            fn write(
                &self,
                _: &str,
                _: Option<&[u8]>,
            ) -> Result<(), super::GoogleCredentialStoreError> {
                panic!("account preview must not write Keychain data")
            }
        }

        #[derive(Default)]
        struct ReadOnlyFakeGoogle(AtomicUsize);
        impl GoogleHttpClient for ReadOnlyFakeGoogle {
            fn send(
                &self,
                request: &GoogleHttpRequest,
                _: usize,
                _: Option<&dyn ReadCancellation>,
            ) -> Result<GoogleHttpResponse, HttpFailure> {
                self.0.fetch_add(1, Ordering::SeqCst);
                let body = if request.url == "https://oauth2.googleapis.com/token" {
                    assert_eq!(request.method, HttpMethod::Post);
                    json!({"access_token":"synthetic-access","token_type":"Bearer","expires_in":3600})
                } else {
                    assert_eq!(request.method, HttpMethod::Get);
                    if request.url == "https://openidconnect.googleapis.com/v1/userinfo" {
                        json!({"sub":"synthetic-subject"})
                    } else {
                        match request.operation {
                            Some(GoogleOperation::CalendarList) => json!({
                                "items":[{"id":"test-calendar","summary":"Calendar","accessRole":"owner"}]
                            }),
                            Some(GoogleOperation::TaskListsList) => json!({
                                "items":[{"id":"test-list","title":"Tasks"}]
                            }),
                            Some(GoogleOperation::TasksList) => json!({
                                "items":[{"id":"test-task","title":"Read-only fixture"}]
                            }),
                            Some(GoogleOperation::EventsList) => json!({"items":[]}),
                            _ => panic!("unexpected preview request"),
                        }
                    }
                };
                Ok(GoogleHttpResponse {
                    status_code: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::to_vec(&body).unwrap(),
                })
            }
        }

        let http = Arc::new(ReadOnlyFakeGoogle::default());
        let range = super::CalendarDatePolicy::range_containing(
            "2026-12-22T09:00:00Z".parse().unwrap(),
            super::CalendarPresentationMode::Month,
            Tz::UTC,
            2,
        )
        .unwrap();
        let snapshot = super::read_account_preview(
            &ReadOnlyFakeLogin,
            http.clone(),
            &range,
            &super::OperationCancellation::new(),
        )
        .unwrap();
        assert_eq!(snapshot.calendars[0].id, "test-calendar");
        assert_eq!(snapshot.task_lists[0].id, "test-list");
        assert_eq!(snapshot.tasks[0].id, "test-task");
        assert_eq!(http.0.load(Ordering::SeqCst), 6);
    }

    #[test]
    fn account_preview_result_updates_only_the_in_memory_workspace() {
        let baseline = WorkspaceSnapshot::empty();
        let (mut app, store) = synthetic_calendar_app(baseline.clone());
        app.demo_mode = true;
        let mut read_result = baseline.clone();
        read_result.fetched_at = "2026-12-22T09:00:00Z".parse().unwrap();
        app.sender
            .send(super::BackgroundMessage::AccountPreviewRead {
                generation: app.generation,
                result: Ok(read_result.clone()),
            })
            .unwrap();
        app.process_background_messages();

        assert_eq!(app.status, WorkspaceUiStatus::Ready);
        assert_eq!(app.snapshot, read_result);
        assert_eq!(store.load(), Some(baseline));
        assert!(app.transport_session.is_none());
        assert!(app.identity.is_none());
        assert!(app.task_metadata_store.is_none());
        assert!(!app.environment().external_services_enabled);
    }

    #[test]
    fn preview_navigation_does_not_invalidate_status_without_normal_credentials() {
        use crate::product_ui::ProductWorkspace;
        for status in [
            WorkspaceUiStatus::Demo,
            WorkspaceUiStatus::Loading,
            WorkspaceUiStatus::Ready,
        ] {
            let (mut app, store) = synthetic_calendar_app(WorkspaceSnapshot::empty());
            app.demo_mode = true;
            app.status = status;
            let generation = app.generation;
            assert!(app.credential.is_none());
            assert!(app.transport_session.is_none());

            app.handle_intent(ProductIntent::SelectWorkspace(ProductWorkspace::Tasks));
            app.handle_intent(ProductIntent::GoToToday);
            app.handle_intent(ProductIntent::SetTaskSort(
                crate::task_ordering::TaskSortMode::Title,
            ));
            app.handle_intent(ProductIntent::SetCalendarMode(
                super::CalendarPresentationMode::Month,
            ));
            app.handle_intent(ProductIntent::SelectWorkspace(ProductWorkspace::Calendar));

            assert_eq!(app.status, status);
            assert_eq!(app.generation, generation);
            assert_eq!(app.feedback, None);
            assert!(app.refresh_cancellation.is_none());
            assert!(app.receiver.try_recv().is_err());
            assert_eq!(store.load(), Some(WorkspaceSnapshot::empty()));
        }
    }

    #[test]
    fn visual_editor_fixture_is_local_to_demo_and_does_not_start_io() {
        use crate::visual_demo::{VisualDemoOptions, VisualSurface};
        let options = VisualDemoOptions {
            surface: VisualSurface::EventEditor,
            narrow: true,
            dark: false,
        };
        let original = WorkspaceSnapshot::empty();
        let (mut app, store) = synthetic_calendar_app(original.clone());
        app.status = WorkspaceUiStatus::Ready;
        app.select_visual_demo(options);
        assert_eq!(app.snapshot, original);

        app.demo_mode = true;
        app.status = WorkspaceUiStatus::Demo;
        app.select_visual_demo(VisualDemoOptions {
            surface: VisualSurface::EventCreate,
            ..options
        });
        app.select_visual_demo(options);
        let (event, calendar) = super::visual_demo_editor_fixture(&app.snapshot).unwrap();
        assert_eq!(event.title, "Команда · статус");
        assert_eq!(calendar.title, "Работа");
        let identity = event.identity();
        app.handle_intent(ProductIntent::DeleteEvent { identity });
        assert!(app.feedback.is_some());
        assert!(super::visual_demo_editor_fixture(&app.snapshot).is_some());
        assert!(!app.environment().external_services_enabled);
        assert!(app.transport_session.is_none());
        assert!(app.credential.is_none());
        assert!(app.receiver.try_recv().is_err());
        assert_eq!(store.load(), Some(original));
    }

    #[test]
    fn demo_mode_blocks_account_mutations_and_external_helpers() {
        let account_intents = [
            ProductIntent::SignIn,
            ProductIntent::Refresh,
            ProductIntent::SetTaskCompleted {
                identity: TaskSelectionIdentity {
                    task_list_id: "demo-tasks".to_owned(),
                    task_id: "demo-task-today".to_owned(),
                },
                completed: true,
            },
            ProductIntent::SetAutomaticNotificationsEnabled(true),
            ProductIntent::SetGoogleTransport(ProductTransport::Gws),
            ProductIntent::CheckForUpdates,
            ProductIntent::OpenSupportPage(SupportProvider::Boosty),
            ProductIntent::CopySupportLink(SupportProvider::CloudTips),
        ];
        assert!(account_intents.iter().all(demo_mode_blocks_intent));
        assert!(!demo_mode_blocks_intent(&ProductIntent::SetAppearance(
            AppearancePreference::Dark
        )));

        let (mut app, store) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.demo_mode = true;
        app.handle_intent(ProductIntent::SignIn);
        app.handle_intent(ProductIntent::Refresh);
        app.handle_intent(ProductIntent::SetTaskCompleted {
            identity: TaskSelectionIdentity {
                task_list_id: "demo-tasks".to_owned(),
                task_id: "demo-task-today".to_owned(),
            },
            completed: true,
        });
        app.handle_intent(ProductIntent::OpenSupportPage(SupportProvider::Boosty));

        assert!(app.sign_in_cancellation.is_none());
        assert!(app.transport_session.is_none());
        assert!(app.diagnostics.is_none());
        assert!(app.identity.is_none());
        assert!(!app.environment().external_services_enabled);
        assert_eq!(store.load(), Some(WorkspaceSnapshot::empty()));
        assert!(app.receiver.try_recv().is_err());
    }

    #[test]
    fn login_item_intents_use_the_native_service_and_demo_blocks_it() {
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let service = FakeLoginItemService::default();
        app.login_item_service = Box::new(service.clone());

        app.handle_intent(ProductIntent::SetLoginAtStartup(true));
        assert_eq!(service.set_calls.get(), 1);
        assert_eq!(service.status.get(), LoginItemStatus::Enabled);
        let display = login_item_settings_display(&service);
        assert!(display.enabled);
        assert!(display.available);
        assert!(!display.approval_required);

        app.handle_intent(ProductIntent::OpenLoginItemSettings);
        assert_eq!(service.settings_calls.get(), 1);

        app.demo_mode = true;
        app.handle_intent(ProductIntent::SetLoginAtStartup(false));
        app.handle_intent(ProductIntent::OpenLoginItemSettings);
        assert_eq!(service.set_calls.get(), 1);
        assert_eq!(service.settings_calls.get(), 1);
    }

    fn attach_synthetic_rest_transport(app: &mut CalendarApp) {
        let configuration = app.configuration.clone().unwrap();
        let credential = app.credential.clone().unwrap();
        let namespace = app.identity.clone().unwrap();
        let runtime = super::GoogleTransportRuntime::new_rest(
            Arc::clone(&app.http),
            configuration,
            credential,
        );
        let journal_path = std::env::temp_dir().join(format!(
            "g-calendar-synthetic-journal-{}-{}.json",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        app.active_transport = super::GoogleTransportKind::Rest;
        app.transport_session = Some(super::GoogleTransportSession {
            kind: super::GoogleTransportKind::Rest,
            executor: Arc::new(runtime),
            mutation_namespace: namespace.clone(),
            journal: Arc::new(super::FileMutationJournalStore::at_path(
                &namespace,
                journal_path,
            )),
        });
    }

    #[test]
    fn gws_transport_session_routes_task_create_and_exact_verification() {
        let directory = std::env::temp_dir().join(format!(
            "g-calendar-app-gws-session-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let executable = directory.join("gws");
        std::fs::write(&executable, b"synthetic executable is never launched").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let task_response =
            br#"{"id":"task-new","title":"Created by gws","status":"needsAction"}"#.to_vec();
        let process = Arc::new(SyntheticGwsProcess {
            responses: Mutex::new(VecDeque::from([
                ProcessResult {
                    exit_code: 0,
                    stdout: task_response.clone(),
                    stderr: Vec::new(),
                },
                ProcessResult {
                    exit_code: 0,
                    stdout: task_response,
                    stderr: Vec::new(),
                },
            ])),
            arguments: Mutex::new(Vec::new()),
        });
        let process_launcher: Arc<dyn GwsProcessLaunching> = process.clone();
        let logger = Arc::new(DiagnosticsLogger::new(directory.join("logs"), true).unwrap());
        let runtime = super::GoogleTransportRuntime::with_gws_executor(
            GoogleGwsExecutor::with_process(executable.clone(), process_launcher),
        )
        .with_diagnostics(Arc::clone(&logger));
        let namespace = super::gws_profile_namespace();
        let journal_path = directory.join("journal/pending-verification.json");
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.task_lists.push(task_list("list-1", "List"));
        let (mut app, _) = synthetic_calendar_app(snapshot);
        app.active_transport = GoogleTransportKind::Gws;
        app.diagnostics = Some(Arc::clone(&logger));
        app.identity = Some(namespace.clone());
        app.transport_session = Some(super::GoogleTransportSession {
            kind: GoogleTransportKind::Gws,
            executor: Arc::new(runtime),
            mutation_namespace: namespace.clone(),
            journal: Arc::new(super::FileMutationJournalStore::at_path(
                &namespace,
                journal_path,
            )),
        });
        app.task_metadata_store = Some(Arc::new(MemoryLocalTaskMetadataStore::default()));
        app.mutation_recovery_complete = true;

        app.start_save_task(
            None,
            "list-1".to_owned(),
            TaskFormData {
                title: "Created by gws".to_owned(),
                notes: None,
                due: None,
                local_reminder_at: None,
            },
        );
        let message = app.receiver.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(
            &message,
            BackgroundMessage::Mutation(message) if message.result.is_ok()
        ));
        app.sender.send(message).unwrap();
        app.process_background_messages();

        assert_eq!(process.arguments.lock().unwrap().len(), 2);
        let arguments = process.arguments.lock().unwrap();
        assert!(arguments[0].join(" ").contains("insert"));
        assert!(arguments[1].join(" ").contains("get"));
        assert_eq!(app.snapshot.tasks.len(), 1);
        assert_eq!(app.snapshot.tasks[0].id, "task-new");
        assert_eq!(app.snapshot.tasks[0].title, "Created by gws");
        logger.flush().unwrap();
        let records = std::fs::read_dir(logger.directory())
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .flat_map(|contents| {
                contents
                    .lines()
                    .map(|line| serde_json::from_str::<Value>(line).unwrap())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 5);
        assert_eq!(records[0]["event"], "requestStarted");
        assert_eq!(records[1]["event"], "requestFinished");
        assert_eq!(records[4]["event"], "mutationFinished");
        assert_eq!(records[4]["operation"], "tasks.tasks.insert");
        assert_eq!(records[4]["outcome"], "success");
        for record in &records {
            let keys = record
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<HashSet<_>>();
            assert!(keys.is_subset(&HashSet::from([
                "time",
                "event",
                "operation",
                "outcome",
                "duration_ms"
            ])));
            assert!(!record.to_string().contains("Created by gws"));
            assert!(!record.to_string().contains("task-new"));
        }
        drop(arguments);
        app.diagnostics = None;
        drop(app);
        drop(logger);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn completing_startup_preferences_persists_and_closes_the_onboarding_step() {
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.product_ui.set_startup_preferences_open(true);

        app.complete_startup_preferences();

        assert!(app.startup_preferences_storage.completed());
        assert!(!app.product_ui.startup_preferences_open());
    }

    fn synthetic_notification_app(
        namespace: String,
        enabled: bool,
        center: Rc<MemoryNotificationCenter>,
    ) -> (CalendarApp, std::path::PathBuf) {
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let directory = std::env::temp_dir().join(format!(
            "g-calendar-app-notifications-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let store = FileNotificationPreferencesStore::new(directory.join("preferences.json"));
        let preferences = NotificationPreferences {
            automatic_notifications_enabled: enabled,
        };
        store.save(preferences).unwrap();
        app.identity = Some(namespace);
        app.notification_preferences = preferences;
        app.notification_preferences_store = Some(store);
        app.notification_center = center;
        app.automatic_notification_generation = 3;
        app.automatic_notification_refresh_in_flight = true;
        app.product_ui
            .restore_automatic_notification_preferences(enabled, "Synthetic notification status");
        (app, directory)
    }

    #[test]
    fn unchanged_event_reminder_save_uses_exact_get_without_google_mutation() {
        let event = local_reminder_event("event-5", "calendar-1");
        let start = *event.start.instant.as_ref().unwrap();
        let end = *event.end.instant.as_ref().unwrap();
        let exact_value = json!({
            "id":event.id,
            "summary":event.title,
            "start":{"dateTime":start.to_rfc3339()},
            "end":{"dateTime":end.to_rfc3339()}
        });
        let http = Arc::new(SyntheticEventReadHttp {
            subject: "synthetic-subject".to_owned(),
            event: exact_value,
            requests: Mutex::new(Vec::new()),
        });
        let configuration =
            GoogleOAuthClientConfiguration::bundled("synthetic.apps.googleusercontent.com")
                .unwrap();
        let credential = GoogleOAuthCredential::new(
            configuration.client_id().to_owned(),
            "synthetic-subject".to_owned(),
            "synthetic-refresh-token".to_owned(),
        );
        let namespace = account_namespace(configuration.client_id(), &credential.subject);
        let identity = event.identity();
        let reminder_store = Arc::new(MemoryLocalEventReminderStore::default());
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_authorization(NotificationAuthorization::Authorized);
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.events.push(event.clone());
        snapshot.calendars.push(notification_calendar("calendar-1"));
        let (mut app, _) = synthetic_calendar_app(snapshot);
        app.identity = Some(namespace.clone());
        app.configuration = Some(configuration);
        app.credential = Some(credential);
        app.http = http.clone();
        attach_synthetic_rest_transport(&mut app);
        app.event_reminder_store = Some(reminder_store.clone());
        app.notification_center = center.clone();
        app.mutation_recovery_complete = true;
        let fire_date = chrono::Utc::now() + chrono::Duration::days(1);
        let event_draft = EventDraft {
            summary: event.title.clone(),
            location: None,
            start: EventTimeDraft::Timed {
                instant: start,
                time_zone: event.start.time_zone_id.clone(),
            },
            end: EventTimeDraft::Timed {
                instant: end,
                time_zone: event.end.time_zone_id.clone(),
            },
        };

        app.start_save_event(
            Some(identity.clone()),
            identity.calendar_id.clone(),
            event_draft,
            Some(fire_date),
        );
        let message = app.receiver.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(
            &message,
            BackgroundMessage::EventReminderExactRead { result: Ok(_), .. }
        ));
        app.sender.send(message).unwrap();
        app.process_background_messages();

        let api_requests = http
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, url)| url.contains("/calendar/v3/"))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(api_requests.len(), 1);
        assert_eq!(api_requests[0].0, HttpMethod::Get);
        assert!(api_requests[0].1.contains("/events/event-5"));
        assert!(!app.mutation_in_flight);
        assert_eq!(
            reminder_store.record(&identity).unwrap().unwrap().fire_date,
            fire_date
        );
        let scheduled_identifier =
            crate::macos_notifications::scoped_event_reminder_identifier(&namespace, &identity)
                .unwrap();
        assert!(app_notification_ids(&center).contains(&scheduled_identifier));
    }

    #[test]
    fn unchanged_task_reminder_save_uses_exact_get_without_google_mutation() {
        let current = task("task-1", "list-1", false);
        let http = Arc::new(SyntheticTaskReadHttp {
            subject: "synthetic-subject".to_owned(),
            task: json!({
                "id":"task-1",
                "title":current.title.clone(),
                "status":"needsAction"
            }),
            requests: Mutex::new(Vec::new()),
        });
        let configuration =
            GoogleOAuthClientConfiguration::bundled("synthetic.apps.googleusercontent.com")
                .unwrap();
        let credential = GoogleOAuthCredential::new(
            configuration.client_id().to_owned(),
            "synthetic-subject".to_owned(),
            "synthetic-refresh-token".to_owned(),
        );
        let namespace = account_namespace(configuration.client_id(), &credential.subject);
        let identity = current.selection_identity();
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.task_lists.push(task_list("list-1", "List"));
        snapshot.tasks.push(current.clone());
        let (mut app, _) = synthetic_calendar_app(snapshot);
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_authorization(NotificationAuthorization::Authorized);
        let metadata_store = Arc::new(MemoryLocalTaskMetadataStore::default());
        app.identity = Some(namespace);
        app.configuration = Some(configuration);
        app.credential = Some(credential);
        app.http = http.clone();
        attach_synthetic_rest_transport(&mut app);
        app.task_metadata_store = Some(metadata_store.clone());
        app.notification_center = center.clone();
        app.mutation_recovery_complete = true;
        let fire_date = Utc::now() + chrono::Duration::days(1);

        app.start_save_task(
            Some(identity),
            "list-1".to_owned(),
            TaskFormData {
                title: current.title.clone(),
                notes: None,
                due: None,
                local_reminder_at: Some(fire_date),
            },
        );
        let message = app.receiver.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(
            &message,
            BackgroundMessage::TaskReminderExactRead { result: Ok(_), .. }
        ));
        app.sender.send(message).unwrap();
        app.process_background_messages();

        let api_requests = http
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, url)| url.contains("/tasks/v1/"))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(api_requests.len(), 1);
        assert_eq!(api_requests[0].0, HttpMethod::Get);
        assert!(api_requests[0].1.contains("/lists/list-1/tasks/task-1"));
        assert!(!app.mutation_in_flight);
        let stored_identity =
            LocalTaskMetadataIdentity::new(app.identity.clone().unwrap(), "task-1").unwrap();
        assert_eq!(
            metadata_store
                .metadata(&stored_identity)
                .unwrap()
                .reminder_at,
            Some(fire_date)
        );
        assert_eq!(
            app_notification_ids(&center).len(),
            1,
            "exact read path should schedule local notification only"
        );
    }

    fn notification_calendar(id: &str) -> CalendarInfo {
        CalendarInfo {
            id: id.to_owned(),
            title: id.to_owned(),
            access_role: "owner".to_owned(),
            time_zone_id: Some("Etc/UTC".to_owned()),
            color_hex: None,
            default_reminders: Some(vec![GooglePopupReminder {
                method: "popup".to_owned(),
                minutes: 15,
            }]),
        }
    }

    fn notification_event(
        id: &str,
        calendar_id: &str,
        start: DateTime<chrono::Utc>,
        has_reminders: bool,
    ) -> CalendarEvent {
        let mut value = json!({
            "id": id,
            "summary": format!("Synthetic {id}"),
            "start": {"dateTime": start.to_rfc3339()},
            "end": {"dateTime": (start + chrono::Duration::minutes(30)).to_rfc3339()},
        });
        if has_reminders {
            value["reminders"] = json!({
                "useDefault": false,
                "overrides": [{"method": "popup", "minutes": 15}]
            });
        }
        CalendarEvent::decode_api(&value, calendar_id).unwrap()
    }

    fn automatic_request(
        namespace: &str,
        calendar_id: &str,
        event_id: &str,
        now: DateTime<chrono::Utc>,
    ) -> NotificationRequest {
        let identity = CalendarEventIdentity {
            calendar_id: calendar_id.to_owned(),
            event_id: event_id.to_owned(),
        };
        let request = AutomaticNotificationRequest {
            identifier: automatic_notification_identifier(namespace, &identity, 15),
            namespace: namespace.to_owned(),
            calendar_id: calendar_id.to_owned(),
            resource_id: event_id.to_owned(),
            offset_minutes: 15,
            title: format!("Synthetic {event_id}"),
            subtitle: None,
            body: String::new(),
            fire_date: now + chrono::Duration::days(5),
        };
        crate::automatic_notifications::to_notification_request(&request)
    }

    fn seed_notification(center: &MemoryNotificationCenter, request: NotificationRequest) {
        center.schedule(request, Box::new(|result| assert!(result.is_ok())));
    }

    fn pending_notification_ids(center: &MemoryNotificationCenter) -> Vec<String> {
        let result = Arc::new(Mutex::new(None));
        let callback_result = Arc::clone(&result);
        center.pending(Box::new(move |pending| {
            *callback_result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(pending);
        }));
        let pending = result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .unwrap()
            .unwrap();
        pending
            .into_iter()
            .map(|request| request.identifier)
            .collect()
    }

    fn notification_center_status(
        center: &MemoryNotificationCenter,
    ) -> crate::macos_notifications::NotificationStatus {
        let result = Arc::new(Mutex::new(None));
        let callback_result = Arc::clone(&result);
        center.status(Box::new(move |status| {
            *callback_result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(status);
        }));
        result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .unwrap()
            .unwrap()
    }

    fn app_notification_ids(center: &MemoryNotificationCenter) -> Vec<String> {
        let result = Arc::new(Mutex::new(None));
        let callback_result = Arc::clone(&result);
        center.pending_identifiers(Box::new(move |identifiers| {
            *callback_result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(identifiers);
        }));
        result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .unwrap()
            .unwrap()
    }

    #[test]
    fn gws_and_demo_profiles_do_not_open_rest_event_reminder_store() {
        assert!(profile_event_reminder_store(GoogleTransportKind::Rest, Some("gws")).is_none());
        assert!(profile_event_reminder_store(GoogleTransportKind::Gws, Some("gws")).is_none());
        assert!(profile_event_reminder_store(GoogleTransportKind::Rest, Some("demo")).is_none());
        assert!(profile_event_reminder_store(GoogleTransportKind::Rest, None).is_none());
    }

    fn local_reminder_event(id: &str, calendar_id: &str) -> CalendarEvent {
        notification_event(
            id,
            calendar_id,
            chrono::Utc::now() + chrono::Duration::days(5),
            false,
        )
    }

    #[test]
    fn event_reminder_save_persists_metadata_before_permission_and_schedule() {
        let namespace = profile('a');
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_authorization(NotificationAuthorization::Authorized);
        let store = Arc::new(MemoryLocalEventReminderStore::default());
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.identity = Some(namespace.clone());
        app.event_reminder_store = Some(store.clone());
        app.notification_center = center.clone();
        let event = local_reminder_event("event-1", "calendar-1");
        let fire_date = chrono::Utc::now() + chrono::Duration::days(2);

        assert!(app.apply_event_reminder_choice(&event, Some(fire_date)));
        assert_eq!(
            store.record(&event.identity()).unwrap().unwrap().fire_date,
            fire_date
        );

        app.process_background_messages();

        let identifier = crate::macos_notifications::scoped_event_reminder_identifier(
            &namespace,
            &event.identity(),
        )
        .unwrap();
        assert!(app_notification_ids(&center).contains(&identifier));
        assert!(
            notification_center_status(&center)
                .authorization
                .allows_scheduling()
        );
    }

    #[test]
    fn event_reminder_denied_permission_keeps_metadata_and_does_not_schedule() {
        let namespace = profile('b');
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_permission_request_result(false);
        let store = Arc::new(MemoryLocalEventReminderStore::default());
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.identity = Some(namespace.clone());
        app.event_reminder_store = Some(store.clone());
        app.notification_center = center.clone();
        let event = local_reminder_event("event-2", "calendar-1");
        let fire_date = chrono::Utc::now() + chrono::Duration::days(3);

        assert!(app.apply_event_reminder_choice(&event, Some(fire_date)));
        assert!(store.record(&event.identity()).unwrap().is_some());
        app.process_background_messages();

        let identifier = crate::macos_notifications::scoped_event_reminder_identifier(
            &namespace,
            &event.identity(),
        )
        .unwrap();
        assert!(!app_notification_ids(&center).contains(&identifier));
        assert_eq!(
            notification_center_status(&center).authorization,
            NotificationAuthorization::Denied
        );
        assert!(store.record(&event.identity()).unwrap().is_some());
    }

    #[test]
    fn event_reminder_scheduler_failure_keeps_saved_metadata() {
        let namespace = profile('c');
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_authorization(NotificationAuthorization::Authorized);
        center.fail_next_schedule();
        let store = Arc::new(MemoryLocalEventReminderStore::default());
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.identity = Some(namespace);
        app.event_reminder_store = Some(store.clone());
        app.notification_center = center.clone();
        let event = local_reminder_event("event-3", "calendar-1");

        assert!(app.apply_event_reminder_choice(
            &event,
            Some(chrono::Utc::now() + chrono::Duration::days(3)),
        ));
        app.process_background_messages();

        assert!(store.record(&event.identity()).unwrap().is_some());
        assert!(
            app.feedback
                .as_deref()
                .is_some_and(|value| value.contains("не удалось запланировать"))
        );
        assert!(app_notification_ids(&center).is_empty());
    }

    #[test]
    fn event_reminder_removal_is_profile_scoped_and_clears_delivered_request() {
        let namespace = profile('d');
        let other_namespace = profile('e');
        let center = Rc::new(MemoryNotificationCenter::default());
        let store = Arc::new(MemoryLocalEventReminderStore::default());
        let other_store = MemoryLocalEventReminderStore::default();
        let event = local_reminder_event("same-event", "calendar-1");
        let fire_date = chrono::Utc::now() + chrono::Duration::days(2);
        let request = crate::macos_notifications::save_event_reminder_metadata(
            store.as_ref(),
            &namespace,
            &event,
            Some(fire_date),
            chrono::Utc::now(),
        )
        .unwrap()
        .unwrap();
        let other_request = crate::macos_notifications::save_event_reminder_metadata(
            &other_store,
            &other_namespace,
            &event,
            Some(fire_date),
            chrono::Utc::now(),
        )
        .unwrap()
        .unwrap();
        seed_notification(&center, request.clone());
        center.mark_delivered(request.clone());
        seed_notification(&center, other_request.clone());
        center.mark_delivered(other_request.clone());

        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.identity = Some(namespace.clone());
        app.event_reminder_store = Some(store.clone());
        app.notification_center = center.clone();
        assert!(app.apply_event_reminder_choice(&event, None));
        app.process_background_messages();
        assert!(
            app.feedback.is_none(),
            "a normal cancellation needs no modal"
        );

        assert!(store.record(&event.identity()).unwrap().is_none());
        assert!(other_store.record(&event.identity()).unwrap().is_some());
        assert_eq!(app_notification_ids(&center), [other_request.identifier]);
        assert_eq!(notification_center_status(&center).delivered_count, 1);
    }

    #[test]
    fn incomplete_or_stale_event_reminder_reads_preserve_metadata_and_requests() {
        let namespace = profile('f');
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_authorization(NotificationAuthorization::Authorized);
        let store = Arc::new(MemoryLocalEventReminderStore::default());
        let event = local_reminder_event("event-4", "calendar-1");
        let request = crate::macos_notifications::save_event_reminder_metadata(
            store.as_ref(),
            &namespace,
            &event,
            Some(chrono::Utc::now() + chrono::Duration::days(2)),
            chrono::Utc::now(),
        )
        .unwrap()
        .unwrap();
        seed_notification(&center, request.clone());
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.identity = Some(namespace.clone());
        app.event_reminder_store = Some(store.clone());
        app.notification_center = center.clone();
        app.event_reminder_generation = 5;

        app.sender
            .send(BackgroundMessage::EventReminderReconcileRead {
                generation: 5,
                namespace: namespace.clone(),
                authorization: NotificationAuthorization::Authorized,
                read: EventReminderRead::default(),
            })
            .unwrap();
        app.process_background_messages();
        let mut cancelled = event.clone();
        cancelled.status = Some("cancelled".to_owned());
        app.sender
            .send(BackgroundMessage::EventReminderReconcileRead {
                generation: 4,
                namespace,
                authorization: NotificationAuthorization::Authorized,
                read: EventReminderRead {
                    observations: HashMap::from([(
                        event.identity(),
                        EventReminderObservation::Present(Box::new(cancelled)),
                    )]),
                    authoritative: true,
                },
            })
            .unwrap();
        app.process_background_messages();

        assert!(store.record(&event.identity()).unwrap().is_some());
        assert_eq!(app_notification_ids(&center), [request.identifier]);
    }

    fn deliver_automatic_read(
        app: &mut CalendarApp,
        generation: u64,
        namespace: String,
        result: Result<AutomaticNotificationRead, crate::google_service::GoogleReadError>,
    ) {
        app.sender
            .send(BackgroundMessage::AutomaticRead {
                generation,
                namespace,
                result,
            })
            .unwrap();
        app.process_background_messages();
    }

    #[test]
    fn automatic_notification_range_includes_lookback_horizon_and_maximum_offset() {
        let now = chrono::Utc::now();
        let range = automatic_notification_read_range(now, chrono_tz::UTC);
        assert_eq!(range.start, now - chrono::Duration::days(1));
        assert_eq!(
            range.end_exclusive,
            now + chrono::Duration::days(30)
                + chrono::Duration::minutes(40_320)
                + chrono::Duration::seconds(1)
        );
    }

    #[test]
    fn explicit_enable_persists_profile_preference_and_requests_permission() {
        let namespace = profile('a');
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_permission_request_result(true);
        let (mut app, directory) = synthetic_notification_app(namespace, false, Rc::clone(&center));

        app.handle_intent(crate::product_ui::ProductIntent::SetAutomaticNotificationsEnabled(true));
        app.process_background_messages();

        assert!(app.notification_preferences.automatic_notifications_enabled);
        assert!(
            app.notification_preferences_store
                .as_ref()
                .unwrap()
                .load()
                .automatic_notifications_enabled
        );
        assert_eq!(
            notification_center_status(&center).authorization,
            NotificationAuthorization::Authorized
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn appearance_and_week_start_intents_persist_legacy_userdefaults_values() {
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());

        app.handle_intent(crate::product_ui::ProductIntent::SetAppearance(
            crate::ui_preferences::AppearancePreference::Dark,
        ));
        app.handle_intent(crate::product_ui::ProductIntent::SetCalendarWeekStart(
            crate::ui_preferences::CalendarWeekStart::System,
        ));

        assert_eq!(
            app.app_preferences_storage
                .string("appAppearance")
                .as_deref(),
            Some("Тёмная")
        );
        assert_eq!(
            app.app_preferences_storage
                .string("calendarWeekStart")
                .as_deref(),
            Some("system")
        );
        assert_eq!(app.environment().first_weekday, system_first_weekday());
    }

    #[test]
    fn workspace_shortcut_intents_validate_persist_and_reset_atomically() {
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let storage = MemoryWorkspaceShortcutStorage {
            settings: Arc::new(Mutex::new(WorkspaceShortcutSettings::default())),
            saves: Arc::new(AtomicUsize::new(0)),
            can_save: Arc::new(AtomicBool::new(true)),
        };
        app.shortcut_preferences_storage = Box::new(storage.clone());

        app.handle_intent(
            crate::product_ui::ProductIntent::SaveWorkspaceShortcutBinding {
                action: WorkspaceShortcutAction::Today,
                binding: WorkspaceShortcutBinding::new("g"),
            },
        );
        assert_eq!(
            app.product_ui
                .workspace_shortcut_settings()
                .binding(WorkspaceShortcutAction::Today)
                .key,
            "g"
        );
        assert_eq!(
            storage.load().binding(WorkspaceShortcutAction::Today).key,
            "g"
        );

        app.handle_intent(
            crate::product_ui::ProductIntent::SaveWorkspaceShortcutBinding {
                action: WorkspaceShortcutAction::Today,
                binding: WorkspaceShortcutBinding::new("q"),
            },
        );
        assert_eq!(
            app.product_ui
                .workspace_shortcut_settings()
                .binding(WorkspaceShortcutAction::Today)
                .key,
            "g"
        );
        assert_eq!(storage.saves.load(Ordering::Relaxed), 1);
        assert!(app.feedback.is_some());

        storage.can_save.store(false, Ordering::Relaxed);
        app.handle_intent(
            crate::product_ui::ProductIntent::SaveWorkspaceShortcutBinding {
                action: WorkspaceShortcutAction::Today,
                binding: WorkspaceShortcutBinding::new("k"),
            },
        );
        assert_eq!(
            app.product_ui
                .workspace_shortcut_settings()
                .binding(WorkspaceShortcutAction::Today)
                .key,
            "g"
        );
        assert_eq!(storage.saves.load(Ordering::Relaxed), 2);

        storage.can_save.store(true, Ordering::Relaxed);
        app.handle_intent(crate::product_ui::ProductIntent::ResetWorkspaceShortcuts);
        assert_eq!(
            app.product_ui
                .workspace_shortcut_settings()
                .binding(WorkspaceShortcutAction::Today)
                .key,
            "t"
        );
        assert_eq!(
            storage.load().binding(WorkspaceShortcutAction::Today).key,
            "t"
        );
        assert_eq!(storage.saves.load(Ordering::Relaxed), 3);
        assert!(app.feedback.is_none());
    }

    #[test]
    fn diagnostics_intent_persists_before_applying_and_keeps_state_on_save_failure() {
        let directory = std::env::temp_dir().join(format!(
            "g-calendar-app-diagnostics-preference-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let diagnostics = Arc::new(DiagnosticsLogger::new(&directory, false).unwrap());
        let storage = MemoryDiagnosticsPreferencesStorage {
            enabled: Arc::new(AtomicBool::new(false)),
            saves: Arc::new(AtomicUsize::new(0)),
            can_save: Arc::new(AtomicBool::new(true)),
        };
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.diagnostics = Some(Arc::clone(&diagnostics));
        app.diagnostics_preferences_storage = Box::new(storage.clone());
        app.product_ui
            .restore_diagnostics_settings(false, "Логирование отключено.");

        app.handle_intent(crate::product_ui::ProductIntent::SetDiagnosticsEnabled(
            true,
        ));
        assert!(diagnostics.is_enabled());
        assert!(storage.enabled.load(Ordering::Relaxed));
        assert!(app.product_ui.diagnostics_enabled());
        assert_eq!(storage.saves.load(Ordering::Relaxed), 1);

        storage.can_save.store(false, Ordering::Relaxed);
        app.handle_intent(crate::product_ui::ProductIntent::SetDiagnosticsEnabled(
            false,
        ));
        assert!(diagnostics.is_enabled());
        assert!(app.product_ui.diagnostics_enabled());
        assert_eq!(storage.saves.load(Ordering::Relaxed), 2);
        assert_eq!(
            app.product_ui.diagnostics_status(),
            "Не удалось сохранить настройку логирования."
        );

        diagnostics.flush().unwrap();
        drop(app);
        drop(diagnostics);
        if directory.exists() {
            std::fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn diagnostics_clear_intent_runs_asynchronously_and_reports_completion() {
        let directory = std::env::temp_dir().join(format!(
            "g-calendar-app-diagnostics-clear-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let diagnostics = Arc::new(DiagnosticsLogger::new(&directory, true).unwrap());
        diagnostics.record(DiagnosticEvent::Launch, None, None, None);
        diagnostics.flush().unwrap();
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.diagnostics = Some(Arc::clone(&diagnostics));

        app.handle_intent(crate::product_ui::ProductIntent::ClearDiagnostics);
        assert_eq!(app.product_ui.diagnostics_status(), "Очищаем логи…");
        let message = app.receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        app.sender.send(message).unwrap();
        app.process_background_messages();
        assert_eq!(app.product_ui.diagnostics_status(), "Логи очищены.");
        diagnostics.flush().unwrap();
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);

        drop(app);
        drop(diagnostics);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn appearance_preference_maps_to_egui_and_installs_both_palettes() {
        assert_eq!(
            appearance_theme_preference(AppearancePreference::System),
            egui::ThemePreference::System
        );
        assert_eq!(
            appearance_theme_preference(AppearancePreference::Light),
            egui::ThemePreference::Light
        );
        assert_eq!(
            appearance_theme_preference(AppearancePreference::Dark),
            egui::ThemePreference::Dark
        );
        assert_eq!(
            visuals_for_theme(egui::Theme::Light).panel_fill,
            crate::product_ui::UiPalette::for_theme(egui::Theme::Light).canvas
        );
        assert_eq!(
            visuals_for_theme(egui::Theme::Dark).panel_fill,
            crate::product_ui::UiPalette::for_theme(egui::Theme::Dark).canvas
        );
    }

    #[test]
    fn opening_settings_reads_notification_status_without_requesting_permission() {
        let (mut app, _) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let center = Rc::new(MemoryNotificationCenter::default());
        center.set_authorization(NotificationAuthorization::Authorized);
        center.set_status_details(
            crate::macos_notifications::NotificationSetting::Enabled,
            crate::macos_notifications::NotificationSetting::Disabled,
            crate::macos_notifications::NotificationAlertStyle::Banner,
            true,
        );
        app.notification_center = center;

        app.handle_intent(crate::product_ui::ProductIntent::OpenSettings);
        app.process_background_messages();

        let lines = app
            .product_ui
            .notification_runtime_status_lines()
            .expect("settings status should have been read");
        assert_eq!(lines[0], "Уведомления разрешены.");
        assert_eq!(lines[1], "Показ уведомлений: включён · звук: выключен.");
        assert_eq!(lines[2], "Стиль: баннеры — закрываются автоматически.");
        assert_eq!(lines[4], "Показ при открытом приложении настроен.");
    }

    #[test]
    fn launch_status_check_never_prompts_when_permission_is_undetermined() {
        let namespace = profile('a');
        let center = Rc::new(MemoryNotificationCenter::default());
        let (mut app, directory) = synthetic_notification_app(namespace, true, Rc::clone(&center));

        app.automatic_notification_refresh_in_flight = false;
        app.start_automatic_authorization_check();
        app.process_background_messages();

        assert_eq!(
            notification_center_status(&center).authorization,
            NotificationAuthorization::NotDetermined
        );
        assert!(
            app.product_ui
                .automatic_notification_status()
                .contains("запросить")
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn successful_refresh_upserts_then_prunes_only_the_current_profile() {
        let namespace = profile('a');
        let other_namespace = profile('b');
        let now = chrono::Utc::now();
        let center = Rc::new(MemoryNotificationCenter::default());
        let (mut app, directory) =
            synthetic_notification_app(namespace.clone(), true, Rc::clone(&center));
        let stale_current = automatic_request(&namespace, "deleted-calendar", "old", now);
        let stale_other = automatic_request(&other_namespace, "deleted-calendar", "old", now);
        seed_notification(&center, stale_current.clone());
        seed_notification(&center, stale_other.clone());

        let new_event =
            notification_event("new", "calendar-a", now + chrono::Duration::days(3), true);
        let read = AutomaticNotificationRead {
            calendars: vec![notification_calendar("calendar-a")],
            events_by_calendar: BTreeMap::from([("calendar-a".to_owned(), vec![new_event])]),
            failed_calendar_ids: BTreeSet::new(),
        };
        deliver_automatic_read(&mut app, 3, namespace.clone(), Ok(read));

        let pending = pending_notification_ids(&center);
        let desired = automatic_request(&namespace, "calendar-a", "new", now).identifier;
        assert!(pending.contains(&desired));
        assert!(!pending.contains(&stale_current.identifier));
        assert!(pending.contains(&stale_other.identifier));
        assert!(
            app.product_ui
                .automatic_notification_status()
                .contains("обновлены")
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn failed_catalog_read_keeps_the_existing_profile_schedule() {
        let namespace = profile('a');
        let now = chrono::Utc::now();
        let center = Rc::new(MemoryNotificationCenter::default());
        let (mut app, directory) =
            synthetic_notification_app(namespace.clone(), true, Rc::clone(&center));
        let existing = automatic_request(&namespace, "calendar-a", "existing", now);
        seed_notification(&center, existing.clone());

        deliver_automatic_read(
            &mut app,
            3,
            namespace,
            Err(crate::google_service::GoogleReadError::ApiFailure),
        );

        assert_eq!(pending_notification_ids(&center), [existing.identifier]);
        assert!(
            app.product_ui
                .automatic_notification_status()
                .contains("расписание сохранено")
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn incomplete_calendars_and_unknown_reminders_protect_existing_requests() {
        let namespace = profile('a');
        let now = chrono::Utc::now();
        let center = Rc::new(MemoryNotificationCenter::default());
        let (mut app, directory) =
            synthetic_notification_app(namespace.clone(), true, Rc::clone(&center));
        let stale_complete = automatic_request(&namespace, "calendar-a", "gone", now);
        let protected_unknown = automatic_request(&namespace, "calendar-a", "unknown", now);
        let protected_failed = automatic_request(&namespace, "calendar-b", "failed", now);
        seed_notification(&center, stale_complete.clone());
        seed_notification(&center, protected_unknown.clone());
        seed_notification(&center, protected_failed.clone());

        let unknown_event = notification_event(
            "unknown",
            "calendar-a",
            now + chrono::Duration::days(3),
            false,
        );
        let read = AutomaticNotificationRead {
            calendars: vec![
                notification_calendar("calendar-a"),
                notification_calendar("calendar-b"),
            ],
            events_by_calendar: BTreeMap::from([("calendar-a".to_owned(), vec![unknown_event])]),
            failed_calendar_ids: BTreeSet::from(["calendar-b".to_owned()]),
        };
        deliver_automatic_read(&mut app, 3, namespace, Ok(read));

        let pending = pending_notification_ids(&center);
        assert!(!pending.contains(&stale_complete.identifier));
        assert!(pending.contains(&protected_unknown.identifier));
        assert!(pending.contains(&protected_failed.identifier));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn failed_upsert_prevents_pruning_stale_notifications() {
        let namespace = profile('a');
        let now = chrono::Utc::now();
        let center = Rc::new(MemoryNotificationCenter::default());
        let (mut app, directory) =
            synthetic_notification_app(namespace.clone(), true, Rc::clone(&center));
        let stale = automatic_request(&namespace, "deleted-calendar", "old", now);
        seed_notification(&center, stale.clone());
        center.fail_next_schedule();
        let event = notification_event("new", "calendar-a", now + chrono::Duration::days(3), true);
        let read = AutomaticNotificationRead {
            calendars: vec![notification_calendar("calendar-a")],
            events_by_calendar: BTreeMap::from([("calendar-a".to_owned(), vec![event])]),
            failed_calendar_ids: BTreeSet::new(),
        };

        deliver_automatic_read(&mut app, 3, namespace.clone(), Ok(read));

        let pending = pending_notification_ids(&center);
        assert_eq!(pending, [stale.identifier]);
        assert!(
            app.product_ui
                .automatic_notification_status()
                .contains("прежнее расписание сохранено")
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn disabling_cleans_only_current_profile_raw_context_and_keeps_delivered_history() {
        let namespace = profile('a');
        let other_namespace = profile('b');
        let center = Rc::new(MemoryNotificationCenter::default());
        let (mut app, directory) =
            synthetic_notification_app(namespace.clone(), true, Rc::clone(&center));
        let corrupt_id = format!("{AUTOMATIC_NOTIFICATION_PREFIX}corrupt");
        let corrupt = NotificationRequest {
            identifier: corrupt_id.clone(),
            title: "Corrupt payload".to_owned(),
            subtitle: None,
            body: String::new(),
            fire_date: chrono::Utc::now() + chrono::Duration::days(1),
            metadata: BTreeMap::from([("workspaceContext".to_owned(), namespace.clone())]),
        };
        seed_notification(&center, corrupt.clone());
        center.mark_delivered(corrupt);
        let other = automatic_request(
            &other_namespace,
            "calendar-b",
            "foreign",
            chrono::Utc::now(),
        );
        seed_notification(&center, other.clone());
        let manual = NotificationRequest {
            identifier: "g-calendar.event.manual".to_owned(),
            title: "Manual".to_owned(),
            subtitle: None,
            body: String::new(),
            fire_date: chrono::Utc::now() + chrono::Duration::days(1),
            metadata: BTreeMap::from([("workspaceContext".to_owned(), namespace.clone())]),
        };
        seed_notification(&center, manual.clone());

        app.handle_intent(
            crate::product_ui::ProductIntent::SetAutomaticNotificationsEnabled(false),
        );
        app.process_background_messages();

        let pending = pending_notification_ids(&center);
        assert!(!pending.contains(&corrupt_id));
        assert!(pending.contains(&other.identifier));
        let owned = Arc::new(Mutex::new(None));
        let owned_result = Arc::clone(&owned);
        center.pending_owned(Box::new(move |result| {
            *owned_result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
        }));
        let owned = owned.lock().unwrap().take().unwrap().unwrap();
        assert!(
            owned
                .iter()
                .any(|summary| summary.identifier == manual.identifier)
        );
        assert_eq!(notification_center_status(&center).delivered_count, 1);
        assert!(!app.notification_preferences.automatic_notifications_enabled);
        assert!(
            !app.notification_preferences_store
                .as_ref()
                .unwrap()
                .load()
                .automatic_notifications_enabled
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stale_automatic_read_generation_cannot_change_pending_notifications() {
        let namespace = profile('a');
        let now = chrono::Utc::now();
        let center = Rc::new(MemoryNotificationCenter::default());
        let (mut app, directory) =
            synthetic_notification_app(namespace.clone(), true, Rc::clone(&center));
        let existing = automatic_request(&namespace, "calendar-a", "existing", now);
        seed_notification(&center, existing.clone());
        let stale_read = AutomaticNotificationRead::default();

        deliver_automatic_read(&mut app, 2, namespace, Ok(stale_read));

        assert_eq!(pending_notification_ids(&center), [existing.identifier]);
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn deliver_mutation_error(
        app: &mut CalendarApp,
        action: MutationAction,
        expectation: MutationExpectation,
        error: GoogleMutationError,
    ) {
        app.mutation_in_flight = true;
        app.sender
            .send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation: app.generation,
                action,
                expectation,
                result: Err(error),
            })))
            .unwrap();
        app.process_background_messages();
    }

    fn deliver_recovery(app: &mut CalendarApp, result: GoogleMutationResult) {
        deliver_recovery_with_operation(app, None, result);
    }

    fn deliver_recovery_with_operation(
        app: &mut CalendarApp,
        operation: Option<GoogleOperation>,
        result: GoogleMutationResult,
    ) {
        deliver_recovery_with_context(app, operation, result, None);
    }

    fn deliver_recovery_with_context(
        app: &mut CalendarApp,
        operation: Option<GoogleOperation>,
        result: GoogleMutationResult,
        recovered_move: Option<VerifiedTaskMove>,
    ) {
        app.sender
            .send(BackgroundMessage::MutationRecovery {
                generation: app.generation,
                operation,
                result: Ok(Some(result)),
                recovered_move: recovered_move.map(Box::new),
            })
            .unwrap();
        app.process_background_messages();
    }

    fn deliver_mutation_success(
        app: &mut CalendarApp,
        action: MutationAction,
        expectation: MutationExpectation,
        result: GoogleMutationResult,
    ) {
        app.mutation_in_flight = true;
        app.sender
            .send(BackgroundMessage::Mutation(Box::new(MutationMessage {
                generation: app.generation,
                action,
                expectation,
                result: Ok(result),
            })))
            .unwrap();
        app.process_background_messages();
    }

    #[test]
    fn synthetic_app_creates_calendar_after_exact_readback() {
        let (mut app, store) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let draft = super::CalendarDraft {
            summary: "Planning".to_owned(),
            time_zone: "Europe/Moscow".to_owned(),
        };
        let insert = json!({"id":"new-calendar"});
        let verified = json!({
            "id":"new-calendar", "summary":"Planning", "accessRole":"owner",
            "timeZone":"Europe/Moscow"
        });
        let executor = SyntheticMutationExecutor::new([
            synthetic_response(insert),
            synthetic_response(verified),
        ]);
        let clock = SyntheticMutationClock;
        let journal = MemoryMutationJournalStore::default();
        let service = synthetic_service(&executor, &clock, &journal);
        assert_eq!(
            service.create_calendar(draft.clone(), MutationAuthorization::ConfirmedDelete),
            Err(GoogleMutationError::AuthorizationRequired)
        );
        assert!(executor.operations().is_empty());
        assert!(app.snapshot.calendars.is_empty());
        let result = service
            .create_calendar(draft.clone(), MutationAuthorization::UserSave)
            .unwrap();
        deliver_mutation_success(
            &mut app,
            MutationAction::CalendarCreation,
            MutationExpectation::CalendarSave(draft),
            result,
        );
        assert_eq!(app.snapshot.calendars.len(), 1);
        assert_eq!(app.snapshot.calendars[0].id, "new-calendar");
        assert_eq!(
            app.snapshot.calendars[0].time_zone_id.as_deref(),
            Some("Europe/Moscow")
        );
        assert_eq!(store.load().unwrap().calendars, app.snapshot.calendars);
        assert_eq!(
            executor.operations(),
            [
                GoogleOperation::CalendarInsert,
                GoogleOperation::CalendarGet
            ]
        );
    }

    #[test]
    fn synthetic_app_recovers_calendar_verification_without_second_insert() {
        let (mut app, store) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        let draft = super::CalendarDraft {
            summary: "Planning".to_owned(),
            time_zone: "Europe/Moscow".to_owned(),
        };
        let first = json!({
            "id":"new-calendar", "summary":"Different name", "accessRole":"owner",
            "timeZone":"Europe/Moscow"
        });
        let verified = json!({
            "id":"new-calendar", "summary":"Planning", "accessRole":"owner",
            "timeZone":"Europe/Moscow"
        });
        let executor = SyntheticMutationExecutor::new([
            synthetic_response(json!({"id":"new-calendar"})),
            synthetic_response(first),
            synthetic_response(verified),
        ]);
        let clock = SyntheticMutationClock;
        let journal = MemoryMutationJournalStore::default();
        let service = synthetic_service(&executor, &clock, &journal);
        let failed = service
            .create_calendar(draft.clone(), MutationAuthorization::UserSave)
            .unwrap_err();
        deliver_mutation_error(
            &mut app,
            MutationAction::CalendarCreation,
            MutationExpectation::CalendarSave(draft.clone()),
            failed,
        );
        assert!(app.snapshot.calendars.is_empty());
        assert!(store.load().unwrap().calendars.is_empty());
        assert_eq!(
            service.create_calendar(draft, MutationAuthorization::UserSave),
            Err(GoogleMutationError::PendingVerification)
        );
        let recovered = service.recheck_pending().unwrap();
        deliver_recovery_with_operation(&mut app, Some(GoogleOperation::CalendarInsert), recovered);
        assert_eq!(app.snapshot.calendars[0].title, "Planning");
        assert_eq!(store.load().unwrap().calendars, app.snapshot.calendars);
        assert_eq!(
            executor.operations(),
            [
                GoogleOperation::CalendarInsert,
                GoogleOperation::CalendarGet,
                GoogleOperation::CalendarGet
            ]
        );
    }

    #[test]
    fn calendar_sidebar_save_intent_drives_app_gws_write_and_readback() {
        #[derive(Default)]
        struct FixtureCalendarGoogle {
            writes: AtomicUsize,
            exact_reads: AtomicUsize,
        }

        impl GwsProcessLaunching for FixtureCalendarGoogle {
            fn launch(
                &self,
                _executable: &std::path::Path,
                arguments: &[String],
                _timeout: Duration,
                _stdout_limit: usize,
                _stderr_limit: usize,
                _cancellation: Option<&dyn ReadCancellation>,
            ) -> Result<ProcessResult, GwsProcessFailure> {
                let fixture = json!({
                    "id":"result-id", "summary":"Family", "timeZone":"UTC",
                    "accessRole":"owner"
                });
                let matches_operation = |service: &str, group: &str, method: &str| {
                    arguments
                        .iter()
                        .take(3)
                        .map(String::as_str)
                        .eq([service, group, method])
                };
                let body = if matches_operation("calendar", "calendars", "insert") {
                    self.writes.fetch_add(1, Ordering::SeqCst);
                    assert!(arguments.iter().any(|arg| {
                        serde_json::from_str::<Value>(arg).is_ok_and(|value| {
                            value == json!({"summary":"Family","timeZone":"UTC"})
                        })
                    }));
                    json!({"id":"result-id"})
                } else if matches_operation("calendar", "calendarList", "get") {
                    self.exact_reads.fetch_add(1, Ordering::SeqCst);
                    assert!(arguments.iter().any(|arg| {
                        serde_json::from_str::<Value>(arg)
                            .is_ok_and(|value| value["calendarId"] == "result-id")
                    }));
                    fixture
                } else if matches_operation("calendar", "calendarList", "list") {
                    json!({"items":[fixture]})
                } else {
                    json!({"items":[]})
                };
                Ok(ProcessResult {
                    exit_code: 0,
                    stdout: serde_json::to_vec(&body).unwrap(),
                    stderr: Vec::new(),
                })
            }
        }

        let directory = std::env::temp_dir().join(format!(
            "g-calendar-create-intent-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let executable = directory.join("fixture-not-launched");
        std::fs::write(&executable, b"fixture never executed").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let process = Arc::new(FixtureCalendarGoogle::default());
        let runtime = super::GoogleTransportRuntime::with_gws_executor(
            GoogleGwsExecutor::with_process(executable, process.clone()),
        );
        let namespace = super::gws_profile_namespace();
        let (mut app, store) = synthetic_calendar_app(WorkspaceSnapshot::empty());
        app.identity = Some(namespace.clone());
        app.transport_session = Some(super::GoogleTransportSession {
            kind: super::GoogleTransportKind::Gws,
            executor: Arc::new(runtime),
            mutation_namespace: namespace.clone(),
            journal: Arc::new(super::FileMutationJournalStore::at_path(
                &namespace,
                directory.join("pending.json"),
            )),
        });
        let intent = ProductIntent::SaveCalendar(super::CalendarDraft {
            summary: " Family ".to_owned(),
            time_zone: "UTC".to_owned(),
        });
        // A missing REST scope is rejected by the shell, not just disabled in UI.
        app.handle_intent(intent.clone());
        assert_eq!(process.writes.load(Ordering::SeqCst), 0);
        assert!(!app.mutation_in_flight);
        app.active_transport = super::GoogleTransportKind::Gws;
        app.handle_intent(intent);
        let message = app.receiver.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(
            &message,
            BackgroundMessage::Mutation(message) if message.result.is_ok()
        ));
        app.sender.send(message).unwrap();
        app.process_background_messages();
        assert_eq!(process.writes.load(Ordering::SeqCst), 1);
        assert_eq!(process.exact_reads.load(Ordering::SeqCst), 1);
        assert_eq!(app.snapshot.calendars[0].id, "result-id");
        assert_eq!(store.load().unwrap().calendars, app.snapshot.calendars);
        drop(app);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn synthetic_app_applies_task_reorder_and_cross_board_move_after_verification() {
        let moving = positioned_task("moving", "list-a", "002");
        let first = positioned_task("first", "list-a", "001");
        let unrelated_same_id = task("moving", "list-c", false);
        let mut initial = WorkspaceSnapshot::empty();
        initial.task_lists = vec![
            task_list("list-a", "Source"),
            task_list("list-b", "Destination"),
            task_list("list-c", "Other"),
        ];
        initial.tasks = vec![moving.clone(), first.clone(), unrelated_same_id.clone()];
        let (mut app, snapshot_store) = synthetic_calendar_app(initial);
        let mut reordered = moving.clone();
        reordered.position = Some("000".to_owned());
        deliver_mutation_success(
            &mut app,
            MutationAction::TaskReorder,
            MutationExpectation::TaskReorder(TaskReorderExpectation {
                identity: moving.selection_identity(),
                previous_sibling_id: Some(first.id.clone()),
            }),
            GoogleMutationResult::TaskVerified(reordered.clone()),
        );
        assert!(app.snapshot.tasks.contains(&reordered));
        assert!(app.snapshot.tasks.contains(&unrelated_same_id));
        assert!(snapshot_store.load().unwrap().tasks.contains(&reordered));

        let source = app
            .snapshot
            .tasks
            .iter()
            .find(|task| task.selection_identity() == moving.selection_identity())
            .unwrap()
            .clone();
        let mut moved = source.clone();
        moved.task_list_id = "list-b".to_owned();
        let namespace = profile('a');
        let metadata_store = std::sync::Arc::new(MemoryLocalTaskMetadataStore::default());
        let source_metadata =
            LocalTaskMetadataIdentity::new(namespace.clone(), source.id.clone()).unwrap();
        metadata_store
            .set(
                &source_metadata,
                LocalTaskMetadata {
                    reminder_at: None,
                    favorite: true,
                },
            )
            .unwrap();
        app.identity = Some(namespace);
        app.task_metadata_store = Some(metadata_store.clone());
        deliver_mutation_success(
            &mut app,
            MutationAction::TaskMove,
            MutationExpectation::TaskMove(TaskMoveExpectation {
                source: source.selection_identity(),
                destination_task_list_id: "list-b".to_owned(),
                source_task: source.clone(),
            }),
            GoogleMutationResult::TaskVerified(moved.clone()),
        );
        assert!(!app.snapshot.tasks.contains(&source));
        assert!(app.snapshot.tasks.contains(&moved));
        assert!(app.snapshot.tasks.contains(&unrelated_same_id));
        assert!(snapshot_store.load().unwrap().tasks.contains(&moved));
        assert!(metadata_store.metadata(&source_metadata).unwrap().favorite);
    }

    #[test]
    fn synthetic_app_moves_metadata_before_cancel_and_finishes_after_cancel_success() {
        let source = task("old-task", "list-a", false);
        let mut destination = source.clone();
        destination.id = "new-task".to_owned();
        destination.task_list_id = "list-b".to_owned();
        let mut initial = WorkspaceSnapshot::empty();
        initial.task_lists = vec![task_list("list-b", "Destination")];
        initial.tasks.push(source.clone());
        let (mut app, snapshot_store) = synthetic_calendar_app(initial);
        let namespace = profile('a');
        let source_metadata =
            LocalTaskMetadataIdentity::new(namespace.clone(), source.id.clone()).unwrap();
        let destination_metadata =
            LocalTaskMetadataIdentity::new(namespace.clone(), destination.id.clone()).unwrap();
        let reminder = Utc::now() + chrono::Duration::minutes(10);
        let metadata_store = Arc::new(MemoryLocalTaskMetadataStore::default());
        metadata_store
            .set(
                &source_metadata,
                LocalTaskMetadata {
                    reminder_at: Some(reminder),
                    favorite: true,
                },
            )
            .unwrap();
        let center = Rc::new(MemoryNotificationCenter::default());
        let old_request = task_reminder_request(&namespace, &source, reminder).unwrap();
        seed_notification(&center, old_request.clone());
        center.mark_delivered(old_request);
        app.identity = Some(namespace.clone());
        app.task_metadata_store = Some(metadata_store.clone());
        app.notification_center = center.clone();

        deliver_mutation_success(
            &mut app,
            MutationAction::TaskMove,
            MutationExpectation::TaskMove(TaskMoveExpectation {
                source: source.selection_identity(),
                destination_task_list_id: "list-b".to_owned(),
                source_task: source.clone(),
            }),
            GoogleMutationResult::TaskVerified(destination.clone()),
        );

        assert!(!app.snapshot.tasks.contains(&source));
        assert!(app.snapshot.tasks.contains(&destination));
        assert!(snapshot_store.load().unwrap().tasks.contains(&destination));
        assert_eq!(
            metadata_store.metadata(&source_metadata).unwrap(),
            LocalTaskMetadata::default()
        );
        assert_eq!(
            metadata_store.metadata(&destination_metadata).unwrap(),
            LocalTaskMetadata {
                reminder_at: Some(reminder),
                favorite: true,
            }
        );
        assert!(
            metadata_store
                .pending_verified_migrations(&namespace)
                .unwrap()
                .is_empty()
        );
        assert!(app_notification_ids(&center).is_empty());
        assert_eq!(notification_center_status(&center).delivered_count, 0);
    }

    #[test]
    fn synthetic_recovery_finishes_changed_id_move_from_exact_hook_context() {
        let source = task("old-task", "list-a", false);
        let mut destination = source.clone();
        destination.id = "new-task".to_owned();
        destination.task_list_id = "list-b".to_owned();
        let initial = WorkspaceSnapshot {
            task_lists: vec![task_list("list-b", "Destination")],
            tasks: vec![source.clone()],
            ..WorkspaceSnapshot::empty()
        };
        let (mut app, snapshot_store) = synthetic_calendar_app(initial);
        let namespace = profile('b');
        let source_metadata =
            LocalTaskMetadataIdentity::new(namespace.clone(), source.id.clone()).unwrap();
        let destination_metadata =
            LocalTaskMetadataIdentity::new(namespace.clone(), destination.id.clone()).unwrap();
        let reminder = Utc::now() + chrono::Duration::minutes(10);
        let metadata_store = Arc::new(MemoryLocalTaskMetadataStore::default());
        metadata_store
            .set(
                &source_metadata,
                LocalTaskMetadata {
                    reminder_at: Some(reminder),
                    favorite: true,
                },
            )
            .unwrap();
        metadata_store
            .prepare_migration(&source_metadata, &destination_metadata)
            .unwrap();
        let migration =
            LocalTaskMetadataMigration::new(source_metadata.clone(), destination_metadata.clone())
                .unwrap();
        metadata_store
            .record_verified_migration(&migration)
            .unwrap();
        let center = Rc::new(MemoryNotificationCenter::default());
        let old_request = task_reminder_request(&namespace, &source, reminder).unwrap();
        seed_notification(&center, old_request);
        app.identity = Some(namespace.clone());
        app.task_metadata_store = Some(metadata_store.clone());
        app.notification_center = center.clone();

        deliver_recovery_with_context(
            &mut app,
            Some(GoogleOperation::TaskMove),
            GoogleMutationResult::TaskVerified(destination.clone()),
            Some(VerifiedTaskMove {
                source: source.selection_identity(),
                destination: destination.clone(),
            }),
        );

        assert!(!app.snapshot.tasks.contains(&source));
        assert!(app.snapshot.tasks.contains(&destination));
        assert!(snapshot_store.load().unwrap().tasks.contains(&destination));
        assert_eq!(
            metadata_store.metadata(&source_metadata).unwrap(),
            LocalTaskMetadata::default()
        );
        assert_eq!(
            metadata_store
                .metadata(&destination_metadata)
                .unwrap()
                .reminder_at,
            Some(reminder)
        );
        assert!(
            metadata_store
                .pending_verified_migrations(&namespace)
                .unwrap()
                .is_empty()
        );
        assert!(app_notification_ids(&center).is_empty());
    }

    #[test]
    fn synthetic_app_recovers_task_move_with_source_and_destination_scoped_reducer() {
        let source = task("same", "source-list", false);
        let unrelated = task("same", "other-list", false);
        let mut moved = source.clone();
        moved.task_list_id = "destination-list".to_owned();
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.task_lists = vec![task_list("destination-list", "Destination")];
        snapshot.tasks = vec![source.clone(), unrelated.clone()];
        let (mut app, snapshot_store) = synthetic_calendar_app(snapshot);
        let namespace = profile('e');
        let metadata_store = std::sync::Arc::new(MemoryLocalTaskMetadataStore::default());
        app.identity = Some(namespace);
        app.task_metadata_store = Some(metadata_store);
        app.pending_task_ordering_recovery = Some((
            MutationAction::TaskMove,
            MutationExpectation::TaskMove(TaskMoveExpectation {
                source: source.selection_identity(),
                destination_task_list_id: "destination-list".to_owned(),
                source_task: source.clone(),
            }),
        ));

        deliver_recovery_with_operation(
            &mut app,
            Some(GoogleOperation::TaskMove),
            GoogleMutationResult::TaskVerified(moved.clone()),
        );

        assert!(!app.snapshot.tasks.contains(&source));
        assert!(app.snapshot.tasks.contains(&moved));
        assert!(app.snapshot.tasks.contains(&unrelated));
        assert!(!snapshot_store.load().unwrap().tasks.contains(&source));
        assert!(snapshot_store.load().unwrap().tasks.contains(&moved));
    }

    #[test]
    fn synthetic_app_executor_recovers_task_delete_and_reduces_the_snapshot() {
        let identity = TaskSelectionIdentity {
            task_list_id: "list-1".to_owned(),
            task_id: "task-1".to_owned(),
        };
        let mut initial = WorkspaceSnapshot::empty();
        let task = task("task-1", "list-1", false);
        initial.tasks.push(task.clone());
        let (mut app, snapshot_store) = synthetic_calendar_app(initial);
        let namespace = profile('d');
        let metadata_identity =
            LocalTaskMetadataIdentity::new(namespace.clone(), identity.task_id.clone()).unwrap();
        let fire_date = Utc::now() + chrono::Duration::minutes(10);
        let metadata_store = Arc::new(MemoryLocalTaskMetadataStore::default());
        metadata_store
            .set(
                &metadata_identity,
                LocalTaskMetadata {
                    reminder_at: Some(fire_date),
                    favorite: true,
                },
            )
            .unwrap();
        let center = Rc::new(MemoryNotificationCenter::default());
        let request = task_reminder_request(&namespace, &task, fire_date).unwrap();
        seed_notification(&center, request);
        app.identity = Some(namespace);
        app.task_metadata_store = Some(metadata_store.clone());
        app.notification_center = center.clone();
        let executor = SyntheticMutationExecutor::new([
            SyntheticMutationPlan::Error(GoogleRunnerError::MutationOutcomeUnknown(
                UnknownOutcomeReason::DeadlineExceeded,
            )),
            synthetic_status(404),
        ]);
        let clock = SyntheticMutationClock;
        let journal = MemoryMutationJournalStore::default();
        let service = synthetic_service(&executor, &clock, &journal);

        let error = service
            .delete_task(&identity, MutationAuthorization::ConfirmedDelete)
            .unwrap_err();
        assert!(
            matches!(error, GoogleMutationError::OutcomeUnknown),
            "unexpected synthetic task deletion result: {error:?}"
        );
        deliver_mutation_error(
            &mut app,
            MutationAction::TaskDeletion,
            MutationExpectation::TaskDelete(identity),
            error,
        );
        assert_eq!(app.snapshot.tasks.len(), 1);
        assert!(!app.mutation_recovery_complete);
        assert_eq!(
            metadata_store
                .metadata(&metadata_identity)
                .unwrap()
                .reminder_at,
            Some(fire_date)
        );

        let recovered = service.recheck_pending().unwrap();
        assert!(matches!(recovered, GoogleMutationResult::ResourceDeleted));
        assert!(service.pending_status().unwrap().is_none());
        deliver_recovery_with_operation(&mut app, Some(GoogleOperation::TaskDelete), recovered);

        assert!(app.snapshot.tasks.is_empty());
        assert!(snapshot_store.load().unwrap().tasks.is_empty());
        assert_eq!(
            metadata_store.metadata(&metadata_identity).unwrap(),
            LocalTaskMetadata::default()
        );
        assert!(app_notification_ids(&center).is_empty());
        assert!(app.mutation_recovery_complete);
        assert_eq!(
            executor
                .operations()
                .iter()
                .filter(|operation| **operation == GoogleOperation::TaskDelete)
                .count(),
            1
        );
    }

    #[test]
    fn synthetic_app_batch_delete_reduces_composite_ids_and_cleans_only_orphaned_reminder() {
        let deleted = task("delete-me", "list-a", true);
        let same_id_other_board = task("same", "list-b", true);
        let same_id_selected_board = task("same", "list-a", true);
        let active = task("active", "list-b", false);
        let mut initial = WorkspaceSnapshot::empty();
        initial.tasks = vec![
            same_id_selected_board.clone(),
            same_id_other_board.clone(),
            deleted.clone(),
            active.clone(),
        ];
        let (mut app, snapshot_store) = synthetic_calendar_app(initial);
        let namespace = profile('8');
        let metadata_store = Arc::new(MemoryLocalTaskMetadataStore::default());
        let fire_date = Utc::now() + chrono::Duration::minutes(20);
        for task_id in ["same", "delete-me"] {
            metadata_store
                .set(
                    &LocalTaskMetadataIdentity::new(namespace.clone(), task_id).unwrap(),
                    LocalTaskMetadata {
                        reminder_at: Some(fire_date),
                        favorite: true,
                    },
                )
                .unwrap();
        }
        let center = Rc::new(MemoryNotificationCenter::default());
        let same_request =
            task_reminder_request(&namespace, &same_id_other_board, fire_date).unwrap();
        let same_identifier = same_request.identifier.clone();
        let deleted_request = task_reminder_request(&namespace, &deleted, fire_date).unwrap();
        let deleted_identifier = deleted_request.identifier.clone();
        seed_notification(&center, same_request);
        seed_notification(&center, deleted_request);
        app.identity = Some(namespace.clone());
        app.task_metadata_store = Some(metadata_store.clone());
        app.notification_center = center.clone();
        app.mutation_in_flight = true;

        let verified = vec![
            same_id_selected_board.selection_identity(),
            deleted.selection_identity(),
        ];
        app.sender
            .send(BackgroundMessage::CompletedTaskDeletion {
                generation: app.generation,
                requested: verified.clone(),
                initial_skipped: 0,
                result: Ok(CompletedTaskDeletionOutcome {
                    verified,
                    ..CompletedTaskDeletionOutcome::default()
                }),
            })
            .unwrap();
        app.process_background_messages();

        assert_eq!(
            app.snapshot.tasks,
            vec![same_id_other_board.clone(), active]
        );
        assert_eq!(snapshot_store.load().unwrap().tasks, app.snapshot.tasks);
        let same_identity = LocalTaskMetadataIdentity::new(namespace.clone(), "same").unwrap();
        assert!(metadata_store.metadata(&same_identity).unwrap().favorite);
        assert_eq!(
            metadata_store
                .metadata(&LocalTaskMetadataIdentity::new(namespace.clone(), "delete-me").unwrap())
                .unwrap(),
            LocalTaskMetadata::default()
        );
        let identifiers = app_notification_ids(&center);
        assert!(identifiers.contains(&same_identifier));
        assert!(!identifiers.contains(&deleted_identifier));
    }

    #[test]
    fn synthetic_app_batch_delete_recovery_preserves_metadata_until_full_verification() {
        let current = task("task-1", "list-a", true);
        let identity = current.selection_identity();
        let mut initial = WorkspaceSnapshot::empty();
        initial.tasks = vec![current.clone()];
        let (mut app, snapshot_store) = synthetic_calendar_app(initial);
        let namespace = profile('9');
        let metadata_store = Arc::new(MemoryLocalTaskMetadataStore::default());
        let metadata_identity =
            LocalTaskMetadataIdentity::new(namespace.clone(), "task-1").unwrap();
        let fire_date = Utc::now() + chrono::Duration::minutes(20);
        metadata_store
            .set(
                &metadata_identity,
                LocalTaskMetadata {
                    reminder_at: Some(fire_date),
                    favorite: true,
                },
            )
            .unwrap();
        let center = Rc::new(MemoryNotificationCenter::default());
        seed_notification(
            &center,
            task_reminder_request(&namespace, &current, fire_date).unwrap(),
        );
        app.identity = Some(namespace);
        app.task_metadata_store = Some(metadata_store.clone());
        app.notification_center = center.clone();
        app.pending_completed_task_deletes_recovery = Some(vec![identity.clone()]);

        app.sender
            .send(BackgroundMessage::MutationRecovery {
                generation: app.generation,
                operation: Some(GoogleOperation::TaskDelete),
                result: Err(GoogleMutationError::VerificationFailed),
                recovered_move: None,
            })
            .unwrap();
        app.process_background_messages();
        assert_eq!(app.snapshot.tasks, vec![current.clone()]);
        assert_eq!(snapshot_store.load().unwrap().tasks, vec![current.clone()]);
        assert_eq!(
            metadata_store
                .metadata(&metadata_identity)
                .unwrap()
                .reminder_at,
            Some(fire_date)
        );
        assert_eq!(
            app.pending_completed_task_deletes_recovery,
            Some(vec![identity.clone()])
        );
        assert!(!app.mutation_recovery_complete);
        assert_eq!(app.status, WorkspaceUiStatus::VerificationRequired);

        deliver_recovery_with_operation(
            &mut app,
            Some(GoogleOperation::TaskDelete),
            GoogleMutationResult::CompletedTasksDeleted(vec![identity]),
        );

        assert!(app.snapshot.tasks.is_empty());
        assert!(snapshot_store.load().unwrap().tasks.is_empty());
        assert_eq!(
            metadata_store.metadata(&metadata_identity).unwrap(),
            LocalTaskMetadata::default()
        );
        assert!(app_notification_ids(&center).is_empty());
        assert!(app.pending_completed_task_deletes_recovery.is_none());
        assert!(app.mutation_recovery_complete);
    }

    #[test]
    fn event_resize_patches_only_end_and_accepts_only_relative_quarter_hours_or_minimum() {
        let mut original = synthetic_event("event-1", "Original title");
        original["start"] =
            json!({"dateTime":"2026-03-09T09:00:00+03:00", "timeZone":"Europe/Moscow"});
        original["end"] =
            json!({"dateTime":"2026-03-09T09:04:00+03:00", "timeZone":"Europe/Moscow"});
        let before = CalendarEvent::decode_api(&original, "cal-1").unwrap();
        let draft = |time| EventTimeDraft::Timed {
            instant: DateTime::parse_from_rfc3339(&format!("2026-03-09T{time}+03:00")).unwrap(),
            time_zone: Some("Europe/Moscow".into()),
        };
        let start = draft("09:00:00");
        let end = draft("09:19:00");
        assert!(super::is_valid_calendar_resize(
            &before,
            &start,
            &end,
            super::CalendarResizeEdge::End
        ));
        assert!(!super::is_valid_calendar_resize(
            &before,
            &start,
            &draft("09:04:00"),
            super::CalendarResizeEdge::End
        ));
        assert!(!super::is_valid_calendar_resize(
            &before,
            &start,
            &draft("09:03:00"),
            super::CalendarResizeEdge::End
        ));
        assert!(!super::is_valid_calendar_resize(
            &before,
            &start,
            &draft("09:20:00"),
            super::CalendarResizeEdge::End
        ));
        assert!(!super::is_valid_calendar_resize(
            &before,
            &draft("09:01:00"),
            &end,
            super::CalendarResizeEdge::End
        ));
        let wrong_zone = EventTimeDraft::Timed {
            instant: DateTime::parse_from_rfc3339("2026-03-09T09:19:00+03:00").unwrap(),
            time_zone: None,
        };
        assert!(!super::is_valid_calendar_resize(
            &before,
            &start,
            &wrong_zone,
            super::CalendarResizeEdge::End
        ));

        let mut resized = original.clone();
        resized["end"]["dateTime"] = json!("2026-03-09T09:19:00+03:00");
        let after = CalendarEvent::decode_api(&resized, "cal-1").unwrap();
        let identity = before.identity();
        let executor = SyntheticMutationExecutor::new([
            synthetic_response(json!({"id":"cal-1","summary":"Calendar","accessRole":"writer"})),
            synthetic_response(original),
            synthetic_response(json!({"id":"event-1"})),
            synthetic_response(resized),
        ]);
        let journal = MemoryMutationJournalStore::default();
        let result = synthetic_service(&executor, &SyntheticMutationClock, &journal)
            .patch_event(
                &identity,
                super::event_patch_for_resize(&start, &end, super::CalendarResizeEdge::End),
                MutationAuthorization::UserSave,
            )
            .unwrap();
        let request = executor.event_patch_body.lock().unwrap();
        assert_eq!(request.as_ref().unwrap().as_object().unwrap().len(), 1);
        assert!(request.as_ref().unwrap().get("end").is_some());
        drop(request);
        let mut initial = WorkspaceSnapshot::empty();
        initial.events.push(before);
        let (mut app, store) = synthetic_calendar_app(initial);
        deliver_mutation_success(
            &mut app,
            MutationAction::EventMove,
            MutationExpectation::EventMove(super::EventMoveExpectation {
                identity,
                start,
                end,
            }),
            result,
        );
        assert_eq!(app.snapshot.events[0], after);
        assert_eq!(store.load().unwrap().events[0], after);
    }

    #[test]
    fn event_resize_patches_only_start_and_accepts_only_relative_quarter_hours_or_minimum() {
        let mut original = synthetic_event("event-1", "Original title");
        original["start"] =
            json!({"dateTime":"2026-03-09T09:00:00+03:00", "timeZone":"Europe/Moscow"});
        original["end"] =
            json!({"dateTime":"2026-03-09T09:04:00+03:00", "timeZone":"Europe/Moscow"});
        let before = CalendarEvent::decode_api(&original, "cal-1").unwrap();
        let draft = |time| EventTimeDraft::Timed {
            instant: DateTime::parse_from_rfc3339(&format!("2026-03-09T{time}+03:00")).unwrap(),
            time_zone: Some("Europe/Moscow".into()),
        };
        let start = draft("08:45:00");
        let end = draft("09:04:00");
        assert!(super::is_valid_calendar_resize(
            &before,
            &start,
            &end,
            super::CalendarResizeEdge::Start
        ));
        assert!(!super::is_valid_calendar_resize(
            &before,
            &draft("09:00:00"),
            &end,
            super::CalendarResizeEdge::Start
        ));
        assert!(!super::is_valid_calendar_resize(
            &before,
            &draft("09:01:00"),
            &end,
            super::CalendarResizeEdge::Start
        ));
        assert!(!super::is_valid_calendar_resize(
            &before,
            &draft("08:44:00"),
            &end,
            super::CalendarResizeEdge::Start
        ));
        assert!(!super::is_valid_calendar_resize(
            &before,
            &start,
            &draft("09:19:00"),
            super::CalendarResizeEdge::Start
        ));
        let wrong_zone = EventTimeDraft::Timed {
            instant: DateTime::parse_from_rfc3339("2026-03-09T08:45:00+03:00").unwrap(),
            time_zone: None,
        };
        assert!(!super::is_valid_calendar_resize(
            &before,
            &wrong_zone,
            &end,
            super::CalendarResizeEdge::Start
        ));

        let mut resized = original.clone();
        resized["start"]["dateTime"] = json!("2026-03-09T08:45:00+03:00");
        let after = CalendarEvent::decode_api(&resized, "cal-1").unwrap();
        let identity = before.identity();
        let executor = SyntheticMutationExecutor::new([
            synthetic_response(json!({"id":"cal-1","summary":"Calendar","accessRole":"writer"})),
            synthetic_response(original),
            synthetic_response(json!({"id":"event-1"})),
            synthetic_response(resized),
        ]);
        let journal = MemoryMutationJournalStore::default();
        let result = synthetic_service(&executor, &SyntheticMutationClock, &journal)
            .patch_event(
                &identity,
                super::event_patch_for_resize(&start, &end, super::CalendarResizeEdge::Start),
                MutationAuthorization::UserSave,
            )
            .unwrap();
        let request = executor.event_patch_body.lock().unwrap();
        assert_eq!(request.as_ref().unwrap().as_object().unwrap().len(), 1);
        assert!(request.as_ref().unwrap().get("start").is_some());
        drop(request);
        let mut initial = WorkspaceSnapshot::empty();
        initial.events.push(before);
        let (mut app, store) = synthetic_calendar_app(initial);
        deliver_mutation_success(
            &mut app,
            MutationAction::EventMove,
            MutationExpectation::EventMove(super::EventMoveExpectation {
                identity,
                start,
                end,
            }),
            result,
        );
        assert_eq!(app.snapshot.events[0], after);
        assert_eq!(store.load().unwrap().events[0], after);
    }

    #[test]
    fn event_drag_patches_only_times_and_updates_after_exact_google_readback() {
        let mut original = synthetic_event("event-1", "Original title");
        original["location"] = json!("Original location");
        let before = CalendarEvent::decode_api(&original, "cal-1").unwrap();
        let identity = before.identity();
        let mut moved = original.clone();
        moved["start"]["dateTime"] = json!("2026-03-09T09:15:00-08:00");
        moved["end"]["dateTime"] = json!("2026-03-09T10:15:00-08:00");
        let after = CalendarEvent::decode_api(&moved, "cal-1").unwrap();
        let start = EventTimeDraft::Timed {
            instant: after.start.instant.unwrap(),
            time_zone: after.start.time_zone_id.clone(),
        };
        let end = EventTimeDraft::Timed {
            instant: after.end.instant.unwrap(),
            time_zone: after.end.time_zone_id.clone(),
        };
        assert!(super::is_new_range_of_same_duration(&before, &start, &end));
        assert!(!super::is_new_range_of_same_duration(
            &before, &start, &start
        ));
        let executor = SyntheticMutationExecutor::new([
            synthetic_response(json!({"id":"cal-1","summary":"Calendar","accessRole":"writer"})),
            synthetic_response(original),
            synthetic_response(json!({"id":"event-1"})),
            synthetic_response(moved),
        ]);
        let journal = MemoryMutationJournalStore::default();
        let result = synthetic_service(&executor, &SyntheticMutationClock, &journal)
            .patch_event(
                &identity,
                super::event_patch_for_move(&start, &end),
                MutationAuthorization::UserSave,
            )
            .unwrap();
        assert_eq!(
            executor.operations(),
            [
                GoogleOperation::CalendarGet,
                GoogleOperation::EventGet,
                GoogleOperation::EventPatch,
                GoogleOperation::EventGet
            ]
        );
        let request = executor.event_patch_body.lock().unwrap();
        assert_eq!(request.as_ref().unwrap().as_object().unwrap().len(), 2);
        assert!(request.as_ref().unwrap().get("start").is_some());
        assert!(request.as_ref().unwrap().get("end").is_some());

        let mut initial = WorkspaceSnapshot::empty();
        initial.events.push(before);
        let (mut app, store) = synthetic_calendar_app(initial);
        deliver_mutation_success(
            &mut app,
            MutationAction::EventMove,
            MutationExpectation::EventMove(super::EventMoveExpectation {
                identity,
                start,
                end,
            }),
            result,
        );
        assert_eq!(app.snapshot.events[0], after);
        assert_eq!(store.load().unwrap().events[0], after);
        assert_eq!(app.snapshot.events[0].title, "Original title");
        assert_eq!(
            app.snapshot.events[0].location.as_deref(),
            Some("Original location")
        );
    }

    struct OptimisticMoveFixture {
        app: CalendarApp,
        store: Arc<MemorySnapshotStore>,
        environment: ProductUiEnvironment,
        expected: super::EventMoveExpectation,
        before: CalendarEvent,
        after: CalendarEvent,
        original_wire: Value,
        moved_wire: Value,
    }

    fn optimistic_move_fixture() -> OptimisticMoveFixture {
        let now = DateTime::parse_from_rfc3339("2026-03-19T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let original_wire = json!({
            "id": "event-1", "summary": "Проверка переноса", "colorId": "11",
            "start": {"dateTime": "2026-03-19T10:00:00Z"},
            "end": {"dateTime": "2026-03-19T11:00:00Z"}
        });
        let mut moved_wire = original_wire.clone();
        moved_wire["start"]["dateTime"] = json!("2026-03-19T12:00:00Z");
        moved_wire["end"]["dateTime"] = json!("2026-03-19T13:00:00Z");
        let before = CalendarEvent::decode_api(&original_wire, "fixture").unwrap();
        let after = CalendarEvent::decode_api(&moved_wire, "fixture").unwrap();
        let range = CalendarDatePolicy::range_containing(
            now,
            CalendarPresentationMode::Day,
            chrono_tz::UTC,
            2,
        )
        .unwrap();
        let coverage = crate::workspace_snapshot::CalendarRangeCoverage::from_range(&range);
        let calendar = crate::domain::CalendarInfo::decode_api(
            &json!({"id":"fixture","summary":"Calendar","accessRole":"owner","backgroundColor":"#128FA8"}),
        )
        .unwrap();
        let snapshot = WorkspaceSnapshot {
            calendars: vec![calendar],
            events: vec![before.clone()],
            calendar_coverage: Some(coverage.clone()),
            calendar_range_entries: Some(vec![
                crate::workspace_snapshot::CalendarRangeCacheEntry {
                    coverage,
                    calendar_ids: vec!["fixture".into()],
                    events: vec![before.clone()],
                    fetched_at: now,
                    last_used_at: now,
                },
            ]),
            fetched_at: now,
            ..WorkspaceSnapshot::empty()
        };
        let (mut app, store) = synthetic_calendar_app(snapshot);
        app.product_ui
            .set_calendar_mode(CalendarPresentationMode::Day);
        crate::ui_typography::install(&app.egui_context);
        let environment = ProductUiEnvironment {
            now,
            ..app.environment()
        };
        let time_draft = |time: &crate::domain::EventTime| EventTimeDraft::Timed {
            instant: time.instant.unwrap(),
            time_zone: time.time_zone_id.clone(),
        };
        let expected = super::EventMoveExpectation {
            identity: before.identity(),
            start: time_draft(&after.start),
            end: time_draft(&after.end),
        };
        OptimisticMoveFixture {
            app,
            store,
            environment,
            expected,
            before,
            after,
            original_wire,
            moved_wire,
        }
    }

    fn rendered_optimistic_move(
        app: &mut CalendarApp,
        environment: ProductUiEnvironment,
    ) -> (f32, bool) {
        let context = app.egui_context.clone();
        let mut output = None;
        // Areas and the calendar's first scroll offset both settle after a frame.
        for _ in 0..2 {
            let mut frame_output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1020.0, 840.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    assert!(app.show_workspace(ui, environment).is_empty());
                },
            );
            frame_output.textures_delta.clear();
            output = Some(frame_output);
        }
        let output = output.unwrap();
        let visible = |label| {
            output.shapes.iter().find_map(|entry| match &entry.shape {
                egui::Shape::Text(text) if text.galley.text() == label => entry
                    .clip_rect
                    .contains(text.pos + text.galley.size() / 2.0)
                    .then_some(text.pos.y),
                _ => None,
            })
        };
        (
            visible("Проверка переноса").expect("event card visible"),
            visible("Проверяем перенос в Google…").is_some()
                || visible("Перенос не подтверждён").is_some(),
        )
    }

    #[test]
    fn event_drop_keeps_rendered_card_at_target_until_one_patch_is_verified() {
        let OptimisticMoveFixture {
            mut app,
            store,
            environment,
            expected,
            before,
            after,
            original_wire,
            moved_wire,
        } = optimistic_move_fixture();
        let (previous_y, was_pending) = rendered_optimistic_move(&mut app, environment);
        assert!(!was_pending);
        let process = Arc::new(SyntheticGwsProcess {
            responses: Mutex::new(
                [
                    json!({"id":"fixture","summary":"Calendar","accessRole":"owner"}),
                    original_wire,
                    json!({"id":"event-1"}),
                    moved_wire,
                ]
                .map(|value| ProcessResult {
                    exit_code: 0,
                    stdout: serde_json::to_vec(&value).unwrap(),
                    stderr: vec![],
                })
                .into(),
            ),
            arguments: Mutex::new(Vec::new()),
        });
        let directory = std::env::temp_dir().join(format!(
            "g-calendar-optimistic-move-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let executable = directory.join("gws");
        std::fs::write(&executable, b"fake gws executable, never launched").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let runtime = super::GoogleTransportRuntime::with_gws_executor(
            GoogleGwsExecutor::with_process(executable, process.clone()),
        );
        let namespace = super::gws_profile_namespace();
        app.active_transport = super::GoogleTransportKind::Gws;
        app.transport_session = Some(super::GoogleTransportSession {
            kind: super::GoogleTransportKind::Gws,
            executor: Arc::new(runtime),
            mutation_namespace: namespace.clone(),
            journal: Arc::new(super::FileMutationJournalStore::at_path(
                &namespace,
                directory.join("pending.json"),
            )),
        });
        app.start_move_calendar_event(
            expected.identity.clone(),
            expected.start.clone(),
            expected.end.clone(),
        );
        assert!(app.mutation_in_flight);
        app.start_move_calendar_event(
            expected.identity.clone(),
            expected.start.clone(),
            expected.end.clone(),
        );
        let (current_y, pending) = rendered_optimistic_move(&mut app, environment);
        assert!((current_y - previous_y - 96.0).abs() < 1.0);
        assert!(pending);
        assert_eq!(app.snapshot.events[0], before);
        assert_eq!(store.load().unwrap().events[0], before);
        let done = app.receiver.recv_timeout(Duration::from_secs(3)).unwrap();
        app.sender.send(done).unwrap();
        app.process_background_messages();
        assert_eq!(app.snapshot.events[0], after);
        assert_eq!(store.load().unwrap().events[0], after);
        assert_eq!(
            rendered_optimistic_move(&mut app, environment),
            (current_y, false)
        );
        let arguments = process.arguments.lock().unwrap();
        let verbs = arguments
            .iter()
            .map(|args| args[2].as_str())
            .collect::<Vec<_>>();
        assert_eq!(verbs, ["get", "get", "patch", "get"]);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn event_move_rolls_back_rejection_but_keeps_unknown_pending_until_exact_recovery() {
        for unknown in [false, true] {
            let OptimisticMoveFixture {
                mut app,
                store,
                environment,
                expected,
                before,
                after,
                ..
            } = optimistic_move_fixture();
            let (origin_y, _) = rendered_optimistic_move(&mut app, environment);
            app.event_move_preview = Some(super::EventMovePreview::new(
                expected.clone(),
                &before,
                &app.snapshot,
            ));
            let (moved_y, pending) = rendered_optimistic_move(&mut app, environment);
            assert!(pending && moved_y > origin_y);
            deliver_mutation_error(
                &mut app,
                MutationAction::EventMove,
                MutationExpectation::EventMove(expected),
                if unknown {
                    GoogleMutationError::OutcomeUnknown
                } else {
                    GoogleMutationError::Unsubmitted
                },
            );
            assert_eq!(app.event_move_preview.is_some(), unknown);
            assert_eq!(store.load().unwrap().events[0], before);
            assert_eq!(app.snapshot.events[0], before);
            // This test uses no transport for the retry; emulate its stable
            // visible status before injecting the already strict read-back.
            app.status = WorkspaceUiStatus::Ready;
            assert_eq!(
                rendered_optimistic_move(&mut app, environment),
                if unknown {
                    (moved_y, true)
                } else {
                    (origin_y, false)
                },
            );
            if unknown {
                deliver_recovery_with_operation(
                    &mut app,
                    Some(GoogleOperation::EventPatch),
                    GoogleMutationResult::EventVerified(after.clone()),
                );
                assert!(app.event_move_preview.is_none());
                assert_eq!(store.load().unwrap().events[0], after);
                app.status = WorkspaceUiStatus::Ready;
                assert_eq!(
                    rendered_optimistic_move(&mut app, environment),
                    (moved_y, false)
                );
            }
        }
    }

    #[test]
    fn synthetic_app_executor_recovers_event_edit_and_updates_the_snapshot() {
        let identity = CalendarEventIdentity {
            calendar_id: "cal-1".to_owned(),
            event_id: "event-1".to_owned(),
        };
        let before = CalendarEvent::from_api_json(
            &synthetic_event("event-1", "Before").to_string(),
            "cal-1",
        )
        .unwrap();
        let start = before.start.instant.unwrap();
        let end = before.end.instant.unwrap();
        let expected = EventSaveExpectation {
            identity: Some(identity.clone()),
            calendar_id: identity.calendar_id.clone(),
            summary: "After".to_owned(),
            start: EventTimeDraft::Timed {
                instant: start,
                time_zone: before.start.time_zone_id.clone(),
            },
            end: EventTimeDraft::Timed {
                instant: end,
                time_zone: before.end.time_zone_id.clone(),
            },
            local_reminder_at: None,
        };
        let mut initial = WorkspaceSnapshot::empty();
        initial.events.push(before);
        let (mut app, snapshot_store) = synthetic_calendar_app(initial);
        let executor = SyntheticMutationExecutor::new([
            synthetic_response(json!({
                "id":"cal-1","summary":"Work","accessRole":"writer",
                "timeZone":"America/Los_Angeles"
            })),
            synthetic_response(synthetic_event("event-1", "Before")),
            SyntheticMutationPlan::Error(GoogleRunnerError::MutationOutcomeUnknown(
                UnknownOutcomeReason::DeadlineExceeded,
            )),
            synthetic_response(synthetic_event("event-1", "After")),
        ]);
        let clock = SyntheticMutationClock;
        let journal = MemoryMutationJournalStore::default();
        let service = synthetic_service(&executor, &clock, &journal);

        let error = service
            .patch_event(
                &identity,
                EventPatch {
                    summary: Some("After".to_owned()),
                    ..EventPatch::default()
                },
                MutationAuthorization::UserSave,
            )
            .unwrap_err();
        assert!(matches!(error, GoogleMutationError::OutcomeUnknown));
        deliver_mutation_error(
            &mut app,
            MutationAction::EventEdit,
            MutationExpectation::EventSave(expected),
            error,
        );
        assert_eq!(app.snapshot.events[0].title, "Before");

        let recovered = service.recheck_pending().unwrap();
        assert!(matches!(recovered, GoogleMutationResult::EventVerified(_)));
        deliver_recovery(&mut app, recovered);

        assert_eq!(app.snapshot.events[0].title, "After");
        assert_eq!(snapshot_store.load().unwrap().events[0].title, "After");
        assert!(app.mutation_recovery_complete);
        assert_eq!(
            executor
                .operations()
                .iter()
                .filter(|operation| **operation == GoogleOperation::EventPatch)
                .count(),
            1
        );
    }

    #[test]
    fn synthetic_app_executor_recovers_task_list_delete_and_removes_its_tasks() {
        let mut initial = WorkspaceSnapshot::empty();
        initial.task_lists = vec![task_list("list-1", "Home"), task_list("list-2", "Work")];
        initial.tasks = vec![task("same", "list-1", false), task("same", "list-2", false)];
        let (mut app, snapshot_store) = synthetic_calendar_app(initial);
        let executor = SyntheticMutationExecutor::new([
            SyntheticMutationPlan::Error(GoogleRunnerError::MutationOutcomeUnknown(
                UnknownOutcomeReason::DeadlineExceeded,
            )),
            synthetic_status(404),
        ]);
        let clock = SyntheticMutationClock;
        let journal = MemoryMutationJournalStore::default();
        let service = synthetic_service(&executor, &clock, &journal);

        let error = service
            .delete_task_list("list-1", MutationAuthorization::ConfirmedDelete)
            .unwrap_err();
        assert!(matches!(error, GoogleMutationError::OutcomeUnknown));
        deliver_mutation_error(
            &mut app,
            MutationAction::TaskListDeletion,
            MutationExpectation::TaskListDelete("list-1".to_owned()),
            error,
        );
        assert_eq!(app.snapshot.task_lists.len(), 2);

        let recovered = service.recheck_pending().unwrap();
        assert!(matches!(recovered, GoogleMutationResult::ResourceDeleted));
        deliver_recovery(&mut app, recovered);

        assert_eq!(app.snapshot.task_lists, vec![task_list("list-2", "Work")]);
        assert_eq!(app.snapshot.tasks, vec![task("same", "list-2", false)]);
        let persisted = snapshot_store.load().unwrap();
        assert_eq!(persisted.task_lists, vec![task_list("list-2", "Work")]);
        assert_eq!(persisted.tasks, vec![task("same", "list-2", false)]);
        assert!(app.mutation_recovery_complete);
        assert_eq!(
            executor
                .operations()
                .iter()
                .filter(|operation| **operation == GoogleOperation::TaskListDelete)
                .count(),
            1
        );
    }
}
