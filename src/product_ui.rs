//! Data-driven, transport-agnostic workspace UI.
//!
//! The UI reads a `WorkspaceSnapshot` and emits typed intents. It does not
//! modify the snapshot, perform network I/O, or authorize Google mutations.

use crate::calendar_cache::CalendarRangeCache;
use crate::calendar_creator::CalendarCreator;
use crate::calendar_policy::{
    CalendarGridLayout, CalendarTimeGridLayout, CalendarTimedCardLayout, CalendarTimedPlacement,
};
use crate::calendar_projection::{CalendarContentState, CalendarWorkspaceProjection};
use crate::calendar_ranges::{CalendarDatePolicy, CalendarDateRange, CalendarPresentationMode};
use crate::domain::{
    CalendarEvent, CalendarEventIdentity, CalendarInfo, DateOnly, GoogleTask, TaskList,
    TaskSelectionIdentity,
};
use crate::google_mutations::{CalendarDraft, EventDraft, EventTimeDraft};
use crate::macos_notifications::{
    NotificationAlertStyle, NotificationAuthorization, NotificationSetting, NotificationStatus,
};
use crate::shortcut_preferences::{
    WorkspaceShortcutAction, WorkspaceShortcutBinding, WorkspaceShortcutSettings,
};
use crate::task_ordering::{TaskOrdering, TaskSortMode};
use crate::task_policy::{self, TaskWorkspaceFilter, TaskWorkspacePresentation};
use crate::task_preferences::TaskWorkspacePreferences;
use crate::ui_icons::{Icon, icon_button, icon_menu_button, paint_icon};
use crate::ui_preferences::{AppearancePreference, CalendarWeekStart};
use crate::ui_typography::{TextRole, font as ui_font, text as ui_text};
use crate::workspace_snapshot::WorkspaceSnapshot;
use crate::{ui_date_picker, ui_dialog};
use chrono::{DateTime, Datelike, Duration, NaiveDateTime, Offset, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use eframe::egui::{self, Color32, RichText};
use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UiPalette {
    pub canvas: Color32,
    pub surface: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub accent: Color32,
    pub selection: Color32,
    pub success: Color32,
    pub overdue: Color32,
    pub task: Color32,
    pub divider: Color32,
}

impl UiPalette {
    /// Saturated blue behind white selected text and checked marks in both themes.
    /// Action surfaces use the shared translucent blue instead.
    pub(crate) const fn primary_button_fill(self) -> Color32 {
        Color32::from_rgb(11, 87, 208)
    }

    pub const fn for_theme(theme: egui::Theme) -> Self {
        match theme {
            egui::Theme::Light => Self {
                canvas: Color32::from_rgb(247, 249, 252),
                surface: Color32::WHITE,
                text_primary: Color32::from_rgb(32, 33, 36),
                text_secondary: Color32::from_rgb(80, 88, 102),
                accent: Color32::from_rgb(11, 87, 208),
                selection: Color32::from_rgb(211, 227, 253),
                success: Color32::from_rgb(19, 115, 51),
                overdue: Color32::from_rgb(178, 28, 25),
                task: Color32::from_rgb(15, 110, 88),
                divider: Color32::from_rgb(222, 226, 234),
            },
            egui::Theme::Dark => Self {
                canvas: Color32::from_rgb(17, 19, 24),
                surface: Color32::from_rgb(27, 29, 35),
                text_primary: Color32::from_rgb(241, 240, 247),
                text_secondary: Color32::from_rgb(194, 197, 206),
                accent: Color32::from_rgb(144, 202, 249),
                selection: Color32::from_rgb(38, 61, 93),
                success: Color32::from_rgb(144, 213, 162),
                overdue: Color32::from_rgb(255, 180, 171),
                task: Color32::from_rgb(114, 213, 181),
                divider: Color32::from_rgb(69, 76, 88),
            },
        }
    }
}

/// Data availability reported by the application shell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkspaceUiStatus {
    Loading,
    SetupRequired,
    SigningIn,
    Demo,
    #[default]
    Ready,
    Offline,
    VerificationRequired,
    Stale,
    Failed,
}

/// Environment values that are supplied by the owning application.
#[derive(Clone, Copy, Debug)]
pub struct ProductUiEnvironment {
    pub now: DateTime<Utc>,
    pub time_zone: Tz,
    /// Foundation-compatible numbering: Sunday is 1 and Saturday is 7.
    pub first_weekday: u32,
    pub appearance: AppearancePreference,
    pub calendar_week_start: CalendarWeekStart,
    pub palette: UiPalette,
    /// False for isolated synthetic/demo sessions. UI must not request
    /// account-backed transports or start updater helpers in that mode.
    pub external_services_enabled: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProductTransport {
    #[default]
    GoogleRest,
    Gws,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SupportProvider {
    #[default]
    CloudTips,
    Boosty,
}

impl SupportProvider {
    pub const ALL: [Self; 2] = [Self::CloudTips, Self::Boosty];

    pub const fn title(self) -> &'static str {
        match self {
            Self::CloudTips => "CloudTips",
            Self::Boosty => "Boosty",
        }
    }

    pub const fn url(self) -> &'static str {
        match self {
            Self::CloudTips => "https://pay.cloudtips.ru/p/bf792932",
            Self::Boosty => "https://boosty.to/gcalendar/donate",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum SupportImage {
    CloudTipsQr,
    CloudTipsLogo,
    BoostyQr,
    BoostyLogo,
}

impl SupportImage {
    #[cfg(test)]
    const ALL: [Self; 4] = [
        Self::CloudTipsQr,
        Self::CloudTipsLogo,
        Self::BoostyQr,
        Self::BoostyLogo,
    ];

    const fn bytes(self) -> &'static [u8] {
        match self {
            Self::CloudTipsQr => include_bytes!("../resources/AuthorSupport/cloudtips-qr.png"),
            Self::CloudTipsLogo => {
                include_bytes!("../resources/AuthorSupport/cloudtips-logo.png")
            }
            Self::BoostyQr => include_bytes!("../resources/AuthorSupport/boosty-qr.png"),
            Self::BoostyLogo => include_bytes!("../resources/AuthorSupport/boosty-logo.png"),
        }
    }

    const fn cache_key(self) -> &'static str {
        match self {
            Self::CloudTipsQr => "support-cloudtips-qr",
            Self::CloudTipsLogo => "support-cloudtips-logo",
            Self::BoostyQr => "support-boosty-qr",
            Self::BoostyLogo => "support-boosty-logo",
        }
    }
}

#[derive(Default)]
struct SupportTextureCache(HashMap<SupportImage, egui::TextureHandle>);

impl fmt::Debug for SupportTextureCache {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SupportTextureCache")
            .field("loaded_images", &self.0.len())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProductWorkspace {
    #[default]
    Calendar,
    Tasks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalendarResizeEdge {
    Start,
    End,
}

/// User actions requested by the UI. The application shell owns their effects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProductIntent {
    SelectWorkspace(ProductWorkspace),
    NavigateCalendar {
        amount: i32,
    },
    GoToToday,
    SetCalendarMode(CalendarPresentationMode),
    ToggleCalendarVisibility {
        calendar_id: String,
        visible: bool,
    },
    SetCalendarSearch(String),
    SetTaskSearch(String),
    SelectTaskList(Option<String>),
    SetTaskFilter(TaskWorkspaceFilter),
    SetTaskPresentation(TaskWorkspacePresentation),
    SetTaskSort(TaskSortMode),
    OpenEvent(CalendarEventIdentity),
    MoveCalendarEvent {
        identity: CalendarEventIdentity,
        start: EventTimeDraft,
        end: EventTimeDraft,
    },
    ResizeCalendarEvent {
        edge: CalendarResizeEdge,
        identity: CalendarEventIdentity,
        start: EventTimeDraft,
        end: EventTimeDraft,
    },
    OpenTask(TaskSelectionIdentity),
    EditTask(TaskSelectionIdentity),
    RequestTaskDeletion(TaskSelectionIdentity),
    SetTaskCompleted {
        identity: TaskSelectionIdentity,
        completed: bool,
    },
    SetTaskFavorite {
        identity: TaskSelectionIdentity,
        favorite: bool,
    },
    ReorderTaskBefore {
        identity: TaskSelectionIdentity,
        before: TaskSelectionIdentity,
    },
    ReorderTaskAfter {
        identity: TaskSelectionIdentity,
        after: TaskSelectionIdentity,
    },
    MoveTaskToBoard {
        identity: TaskSelectionIdentity,
        destination_task_list_id: String,
    },
    SaveTask {
        identity: Option<TaskSelectionIdentity>,
        task_list_id: String,
        task: TaskFormData,
    },
    SaveTaskList {
        identity: Option<String>,
        task_list: TaskListFormData,
    },
    DeleteTaskList {
        identity: String,
    },
    DeleteTask {
        identity: TaskSelectionIdentity,
    },
    DeleteCompletedTasks {
        identities: Vec<TaskSelectionIdentity>,
    },
    SaveEvent {
        identity: Option<CalendarEventIdentity>,
        calendar_id: String,
        event: EventDraft,
        local_reminder_at: Option<DateTime<Utc>>,
    },
    DeleteEvent {
        identity: CalendarEventIdentity,
    },
    SaveCalendar(CalendarDraft),
    RetryCalendarVerification,
    CreateEvent,
    CreateTask,
    Refresh,
    SignIn,
    CancelSignIn,
    OpenSettings,
    SignOut,
    RefreshNotificationStatus,
    SetAppearance(AppearancePreference),
    SetCalendarWeekStart(CalendarWeekStart),
    SetAutomaticNotificationsEnabled(bool),
    SetDiagnosticsEnabled(bool),
    OpenDiagnosticsFolder,
    ClearDiagnostics,
    SetGoogleTransport(ProductTransport),
    SetGwsExecutablePath(String),
    CheckGwsExecutable,
    SetAutomaticUpdatesEnabled(bool),
    CheckForUpdates,
    SetLoginAtStartup(bool),
    OpenLoginItemSettings,
    CompleteStartupPreferences,
    OpenSupport,
    OpenSupportPage(SupportProvider),
    CopySupportLink(SupportProvider),
    SaveWorkspaceShortcutBinding {
        action: WorkspaceShortcutAction,
        binding: WorkspaceShortcutBinding,
    },
    ResetWorkspaceShortcuts,
}

#[derive(Clone, Debug)]
struct TaskDragPayload {
    visual_index: usize,
    identity: TaskSelectionIdentity,
    parent: Option<String>,
    completed: bool,
    due: Option<DateOnly>,
}

/// A validated task form value. Notes and title are redacted from diagnostics.
#[derive(Clone, PartialEq, Eq)]
pub struct TaskFormData {
    pub title: String,
    pub notes: Option<String>,
    pub due: Option<DateOnly>,
    pub local_reminder_at: Option<DateTime<Utc>>,
}

impl fmt::Debug for TaskFormData {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TaskFormData")
            .field("title", &"[REDACTED]")
            .field("notes", &self.notes.as_ref().map(|_| "[REDACTED]"))
            .field("has_due", &self.due.is_some())
            .field("has_local_reminder", &self.local_reminder_at.is_some())
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct TaskListFormData {
    pub title: String,
}

impl fmt::Debug for TaskListFormData {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TaskListFormData")
            .field("has_title", &!self.title.is_empty())
            .finish()
    }
}

#[derive(Default)]
struct TaskEditorDraft {
    identity: Option<TaskSelectionIdentity>,
    task_list_id: Option<String>,
    focus_title_on_open: bool,
    title: String,
    notes: String,
    due: String,
    local_reminder_enabled: bool,
    local_reminder_at: String,
    error: Option<String>,
    saving: bool,
    delete_confirmation: bool,
    delete_from_menu: bool,
}

#[derive(Default)]
struct TaskListEditorDraft {
    identity: Option<String>,
    focus_title_on_open: bool,
    title: String,
    error: Option<String>,
    saving: bool,
    delete_confirmation: bool,
}

impl fmt::Debug for TaskListEditorDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TaskListEditorDraft")
            .field("editing", &self.identity.is_some())
            .field("has_title", &!self.title.is_empty())
            .field("has_error", &self.error.is_some())
            .field("saving", &self.saving)
            .field("delete_confirmation", &self.delete_confirmation)
            .finish()
    }
}

#[derive(Default)]
struct EventEditorDraft {
    identity: Option<CalendarEventIdentity>,
    calendar_id: Option<String>,
    focus_title_on_open: bool,
    title: String,
    all_day: bool,
    start: String,
    end: String,
    time_zone_id: String,
    local_reminder_enabled: bool,
    local_reminder_at: String,
    error: Option<String>,
    saving: bool,
    delete_confirmation: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CalendarDraftSlot {
    Timed(DateTime<Utc>),
    AllDay(DateOnly),
}

impl fmt::Debug for TaskEditorDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TaskEditorDraft")
            .field("editing", &self.identity.is_some())
            .field("has_task_list", &self.task_list_id.is_some())
            .field("has_title", &!self.title.is_empty())
            .field("has_notes", &!self.notes.is_empty())
            .field("has_due", &!self.due.is_empty())
            .field("local_reminder_enabled", &self.local_reminder_enabled)
            .field("has_local_reminder_at", &!self.local_reminder_at.is_empty())
            .field("has_error", &self.error.is_some())
            .field("saving", &self.saving)
            .field("delete_confirmation", &self.delete_confirmation)
            .finish()
    }
}

impl fmt::Debug for EventEditorDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EventEditorDraft")
            .field("editing", &self.identity.is_some())
            .field("has_calendar", &self.calendar_id.is_some())
            .field("has_title", &!self.title.is_empty())
            .field("all_day", &self.all_day)
            .field("has_start", &!self.start.is_empty())
            .field("has_end", &!self.end.is_empty())
            .field("time_zone_id", &self.time_zone_id)
            .field("local_reminder_enabled", &self.local_reminder_enabled)
            .field("has_local_reminder_at", &!self.local_reminder_at.is_empty())
            .field("has_error", &self.error.is_some())
            .field("saving", &self.saving)
            .field("delete_confirmation", &self.delete_confirmation)
            .finish()
    }
}

#[derive(Default)]
struct AccountAvatarTexture(Option<egui::TextureHandle>);

impl fmt::Debug for AccountAvatarTexture {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AccountAvatarTexture")
            .field("available", &self.0.is_some())
            .finish()
    }
}

/// Local presentation state. Persistent preferences are owned by the caller.
#[derive(Debug)]
pub struct ProductUiState {
    toolbar_refresh_blocked: bool,
    demo_mode: bool,
    account_preview: bool,
    google_account_avatar: AccountAvatarTexture,
    workspace: ProductWorkspace,
    calendar_mode: CalendarPresentationMode,
    calendar_cursor: Option<DateTime<Utc>>,
    visible_calendar_ids: Option<HashSet<String>>,
    selected_calendar_id: Option<String>,
    known_calendar_ids: HashSet<String>,
    calendar_search: String,
    selected_task_list_id: Option<String>,
    task_filter: TaskWorkspaceFilter,
    task_presentation: TaskWorkspacePresentation,
    task_preferences: TaskWorkspacePreferences,
    favorite_task_ids: HashSet<String>,
    task_search: String,
    search_focus_requested: bool,
    task_editor: Option<TaskEditorDraft>,
    task_list_editor: Option<TaskListEditorDraft>,
    app_feedback_open: bool,
    completed_delete_confirmation: Option<Vec<TaskSelectionIdentity>>,
    completed_delete_in_progress: bool,
    #[cfg(test)]
    task_options_menu_rect: egui::Rect,
    #[cfg(test)]
    completed_delete_request_rect: egui::Rect,
    #[cfg(test)]
    completed_delete_confirm_rect: egui::Rect,
    event_editor: Option<EventEditorDraft>,
    calendar_creator: CalendarCreator,
    can_create_calendars: bool,
    settings_open: bool,
    startup_preferences_open: bool,
    onboarding_status: String,
    sign_in_available: bool,
    sidebar_visible: bool,
    google_transport: ProductTransport,
    gws_executable_path: String,
    gws_executable_path_draft: String,
    google_transport_status: String,
    google_sign_out_available: bool,
    google_sign_out_confirmation: bool,
    automatic_updates_enabled: bool,
    updater_available: bool,
    updater_can_check: bool,
    app_version_description: String,
    updater_status: String,
    login_at_startup_enabled: bool,
    login_item_available: bool,
    login_item_updating: bool,
    login_item_approval_required: bool,
    login_item_status: String,
    support_open: bool,
    support_provider: SupportProvider,
    support_status: Option<String>,
    support_textures: SupportTextureCache,
    automatic_notifications_enabled: bool,
    automatic_notifications_status: String,
    diagnostics_enabled: bool,
    diagnostics_status: String,
    notification_status: NotificationStatusDisplay,
    shortcut_settings: WorkspaceShortcutSettings,
    shortcut_drafts: HashMap<WorkspaceShortcutAction, WorkspaceShortcutBinding>,
    shortcut_errors: HashMap<WorkspaceShortcutAction, String>,
    palette: UiPalette,
    #[cfg(test)]
    shortcut_apply_rects: HashMap<WorkspaceShortcutAction, egui::Rect>,
    #[cfg(test)]
    shortcut_reset_rect: egui::Rect,
    #[cfg(test)]
    onboarding_control_rects: OnboardingControlRects,
}

#[derive(Debug, Default)]
enum NotificationStatusDisplay {
    #[default]
    Loading,
    Ready(NotificationStatus),
    Failed,
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(test), allow(dead_code))]
struct SettingsControlRects {
    automatic_notifications: egui::Rect,
    diagnostics_enabled: egui::Rect,
    diagnostics_open_folder: egui::Rect,
    diagnostics_clear: egui::Rect,
    dark_appearance: egui::Rect,
    sunday_week_start: egui::Rect,
    gws_transport: egui::Rect,
    gws_path_check: egui::Rect,
    automatic_updates: egui::Rect,
    check_updates: egui::Rect,
    login_at_startup: egui::Rect,
    open_login_item_settings: egui::Rect,
    open_support: egui::Rect,
}

impl Default for SettingsControlRects {
    fn default() -> Self {
        Self {
            automatic_notifications: egui::Rect::NOTHING,
            diagnostics_enabled: egui::Rect::NOTHING,
            diagnostics_open_folder: egui::Rect::NOTHING,
            diagnostics_clear: egui::Rect::NOTHING,
            dark_appearance: egui::Rect::NOTHING,
            sunday_week_start: egui::Rect::NOTHING,
            gws_transport: egui::Rect::NOTHING,
            gws_path_check: egui::Rect::NOTHING,
            automatic_updates: egui::Rect::NOTHING,
            check_updates: egui::Rect::NOTHING,
            login_at_startup: egui::Rect::NOTHING,
            open_login_item_settings: egui::Rect::NOTHING,
            open_support: egui::Rect::NOTHING,
        }
    }
}

struct UpdaterSettingsControlRects {
    automatic_updates: egui::Rect,
    check_updates: egui::Rect,
    login_at_startup: egui::Rect,
    open_login_item_settings: egui::Rect,
}

impl Default for UpdaterSettingsControlRects {
    fn default() -> Self {
        Self {
            automatic_updates: egui::Rect::NOTHING,
            check_updates: egui::Rect::NOTHING,
            login_at_startup: egui::Rect::NOTHING,
            open_login_item_settings: egui::Rect::NOTHING,
        }
    }
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(test), allow(dead_code))]
struct OnboardingControlRects {
    sign_in: egui::Rect,
    cancel_sign_in: egui::Rect,
    open_settings: egui::Rect,
    startup_updates: egui::Rect,
    startup_login_item: egui::Rect,
    startup_complete: egui::Rect,
}

impl Default for OnboardingControlRects {
    fn default() -> Self {
        Self {
            sign_in: egui::Rect::NOTHING,
            cancel_sign_in: egui::Rect::NOTHING,
            open_settings: egui::Rect::NOTHING,
            startup_updates: egui::Rect::NOTHING,
            startup_login_item: egui::Rect::NOTHING,
            startup_complete: egui::Rect::NOTHING,
        }
    }
}

impl Default for ProductUiState {
    fn default() -> Self {
        let shortcut_settings = WorkspaceShortcutSettings::default();
        let shortcut_drafts = WorkspaceShortcutAction::ALL
            .into_iter()
            .map(|action| (action, shortcut_settings.binding(action)))
            .collect();
        Self {
            toolbar_refresh_blocked: false,
            demo_mode: false,
            account_preview: false,
            google_account_avatar: AccountAvatarTexture::default(),
            workspace: ProductWorkspace::Calendar,
            calendar_mode: CalendarPresentationMode::Week,
            calendar_cursor: None,
            visible_calendar_ids: None,
            selected_calendar_id: None,
            known_calendar_ids: HashSet::new(),
            calendar_search: String::new(),
            selected_task_list_id: None,
            task_filter: TaskWorkspaceFilter::All,
            task_presentation: TaskWorkspacePresentation::List,
            task_preferences: TaskWorkspacePreferences::default(),
            favorite_task_ids: HashSet::new(),
            task_search: String::new(),
            search_focus_requested: false,
            task_editor: None,
            task_list_editor: None,
            app_feedback_open: false,
            completed_delete_confirmation: None,
            completed_delete_in_progress: false,
            #[cfg(test)]
            task_options_menu_rect: egui::Rect::NOTHING,
            #[cfg(test)]
            completed_delete_request_rect: egui::Rect::NOTHING,
            #[cfg(test)]
            completed_delete_confirm_rect: egui::Rect::NOTHING,
            event_editor: None,
            calendar_creator: CalendarCreator::default(),
            can_create_calendars: false,
            settings_open: false,
            startup_preferences_open: false,
            onboarding_status: "После входа загрузим ваши календари и задачи.".to_owned(),
            sign_in_available: true,
            sidebar_visible: true,
            google_transport: ProductTransport::GoogleRest,
            gws_executable_path: String::new(),
            gws_executable_path_draft: String::new(),
            google_transport_status: "Используется подключение аккаунта Google.".to_owned(),
            google_sign_out_available: false,
            google_sign_out_confirmation: false,
            automatic_updates_enabled: true,
            updater_available: false,
            updater_can_check: false,
            app_version_description: "Версия —".to_owned(),
            updater_status: "Обновления недоступны в этом режиме.".to_owned(),
            login_at_startup_enabled: false,
            login_item_available: false,
            login_item_updating: false,
            login_item_approval_required: false,
            login_item_status: "Статус запуска при входе недоступен.".to_owned(),
            support_open: false,
            support_provider: SupportProvider::CloudTips,
            support_status: None,
            support_textures: SupportTextureCache::default(),
            automatic_notifications_enabled: true,
            automatic_notifications_status: "Проверяем разрешение macOS…".to_owned(),
            diagnostics_enabled: false,
            diagnostics_status: "Локальная диагностика выключена.".to_owned(),
            notification_status: NotificationStatusDisplay::Loading,
            shortcut_settings,
            shortcut_drafts,
            shortcut_errors: HashMap::new(),
            palette: UiPalette::for_theme(egui::Theme::Light),
            #[cfg(test)]
            shortcut_apply_rects: HashMap::new(),
            #[cfg(test)]
            shortcut_reset_rect: egui::Rect::NOTHING,
            #[cfg(test)]
            onboarding_control_rects: OnboardingControlRects::default(),
        }
    }
}

fn integration_permission_card(
    ui: &mut egui::Ui,
    palette: &UiPalette,
    symbol: Icon,
    title: &str,
    description: &str,
) {
    egui::Frame::group(ui.style())
        .fill(palette.surface)
        .show(ui, |ui| {
            ui.set_min_width(440.0);
            ui.horizontal(|ui| {
                let (bounds, _) =
                    ui.allocate_exact_size(egui::vec2(29.0, 29.0), egui::Sense::hover());
                paint_icon(ui.painter(), bounds, symbol, palette.accent);
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).strong().color(palette.text_primary));
                    ui.label(
                        RichText::new(description)
                            .small()
                            .color(palette.text_secondary),
                    );
                });
            });
        });
}

impl ProductUiState {
    pub fn set_toolbar_refresh_blocked(&mut self, blocked: bool) {
        self.toolbar_refresh_blocked = blocked;
    }

    pub fn set_demo_mode(&mut self, enabled: bool) {
        self.demo_mode = enabled;
    }

    /// Marks an account-backed preview without enabling editing or services.
    pub fn set_account_preview(&mut self, enabled: bool) {
        self.account_preview = enabled;
    }

    pub(crate) fn set_google_account_avatar(&mut self, texture: Option<egui::TextureHandle>) {
        self.google_account_avatar.0 = texture;
    }

    pub fn workspace(&self) -> ProductWorkspace {
        self.workspace
    }

    pub fn calendar_mode(&self) -> CalendarPresentationMode {
        self.calendar_mode
    }

    pub fn task_filter(&self) -> TaskWorkspaceFilter {
        self.task_filter
    }

    pub fn task_presentation(&self) -> TaskWorkspacePresentation {
        self.task_presentation
    }

    pub fn task_sort(&self) -> TaskSortMode {
        self.task_preferences.unified_sort_mode()
    }

    pub fn automatic_notification_status(&self) -> &str {
        &self.automatic_notifications_status
    }

    pub fn restore_automatic_notification_preferences(
        &mut self,
        enabled: bool,
        status: impl Into<String>,
    ) {
        self.automatic_notifications_enabled = enabled;
        self.automatic_notifications_status = status.into();
    }

    pub fn set_automatic_notification_status(&mut self, status: impl Into<String>) {
        self.automatic_notifications_status = status.into();
    }

    pub fn diagnostics_enabled(&self) -> bool {
        self.diagnostics_enabled
    }

    pub fn diagnostics_status(&self) -> &str {
        &self.diagnostics_status
    }

    /// Restores diagnostics preferences and runtime status from the app shell.
    pub fn restore_diagnostics_settings(&mut self, enabled: bool, status: impl Into<String>) {
        self.diagnostics_enabled = enabled;
        self.diagnostics_status = status.into();
    }

    /// Updates the diagnostics status after an app-shell operation completes.
    pub fn set_diagnostics_status(&mut self, status: impl Into<String>) {
        self.diagnostics_status = status.into();
    }

    pub fn set_settings_open(&mut self, open: bool) {
        self.settings_open = open;
    }

    pub fn set_startup_preferences_open(&mut self, open: bool) {
        self.startup_preferences_open = open;
    }

    pub fn startup_preferences_open(&self) -> bool {
        self.startup_preferences_open
    }

    pub fn set_onboarding_status(&mut self, status: impl Into<String>) {
        self.onboarding_status = status.into();
    }

    pub fn set_sign_in_available(&mut self, available: bool) {
        self.sign_in_available = available;
    }

    pub fn restore_google_transport_settings(
        &mut self,
        transport: ProductTransport,
        executable_path: impl Into<String>,
        status: impl Into<String>,
    ) {
        let executable_path = executable_path.into();
        self.google_transport = transport;
        self.gws_executable_path = executable_path.clone();
        self.gws_executable_path_draft = executable_path;
        self.google_transport_status = status.into();
    }

    pub fn google_transport(&self) -> ProductTransport {
        self.google_transport
    }

    pub fn gws_executable_path(&self) -> &str {
        &self.gws_executable_path
    }

    pub fn set_google_sign_out_available(&mut self, available: bool) {
        self.google_sign_out_available = available;
        if !available {
            self.google_sign_out_confirmation = false;
        }
    }

    fn can_show_google_sign_out(&self, environment: ProductUiEnvironment) -> bool {
        self.google_sign_out_available
            && environment.external_services_enabled
            && !self.demo_mode
            && !self.account_preview
            && self.google_transport == ProductTransport::GoogleRest
    }

    pub fn set_google_transport_status(&mut self, status: impl Into<String>) {
        self.google_transport_status = status.into();
    }

    pub fn restore_updater_settings(
        &mut self,
        automatic_enabled: bool,
        available: bool,
        can_check: bool,
        version: impl Into<String>,
        status: impl Into<String>,
    ) {
        self.automatic_updates_enabled = automatic_enabled;
        self.updater_available = available;
        self.updater_can_check = can_check;
        self.app_version_description = version.into();
        self.updater_status = status.into();
    }

    pub fn set_updater_status(&mut self, can_check: bool, status: impl Into<String>) {
        self.updater_can_check = can_check;
        self.updater_status = status.into();
    }

    pub fn restore_login_item_settings(
        &mut self,
        enabled: bool,
        available: bool,
        status: impl Into<String>,
    ) {
        self.login_at_startup_enabled = enabled;
        self.login_item_available = available;
        self.login_item_status = status.into();
    }

    pub fn set_login_item_state(
        &mut self,
        updating: bool,
        approval_required: bool,
        status: impl Into<String>,
    ) {
        self.login_item_updating = updating;
        self.login_item_approval_required = approval_required;
        self.login_item_status = status.into();
    }

    pub fn set_support_open(&mut self, open: bool) {
        self.support_open = open;
        self.support_status = None;
    }

    pub fn set_support_status(&mut self, status: impl Into<String>) {
        self.support_status = Some(status.into());
    }

    /// Applies persisted shortcut preferences to the presentation state.
    /// Drafts and validation errors reset only after the owner confirms the
    /// preference write by restoring the saved model.
    pub fn restore_workspace_shortcuts(&mut self, settings: WorkspaceShortcutSettings) {
        self.shortcut_drafts = WorkspaceShortcutAction::ALL
            .into_iter()
            .map(|action| (action, settings.binding(action)))
            .collect();
        self.shortcut_errors.clear();
        self.shortcut_settings = settings;
    }

    pub fn workspace_shortcut_settings(&self) -> &WorkspaceShortcutSettings {
        &self.shortcut_settings
    }

    pub fn set_notification_runtime_status(&mut self, status: NotificationStatus) {
        self.notification_status = NotificationStatusDisplay::Ready(status);
    }

    pub fn set_notification_runtime_status_failed(&mut self) {
        self.notification_status = NotificationStatusDisplay::Failed;
    }

    pub fn begin_notification_runtime_status_refresh(&mut self) {
        self.notification_status = NotificationStatusDisplay::Loading;
    }

    pub fn notification_runtime_status_lines(&self) -> Option<[String; 5]> {
        match &self.notification_status {
            NotificationStatusDisplay::Ready(status) => {
                Some(Self::notification_status_lines(status))
            }
            NotificationStatusDisplay::Loading | NotificationStatusDisplay::Failed => None,
        }
    }

    pub fn set_theme(&mut self, theme: egui::Theme) {
        self.palette = UiPalette::for_theme(theme);
    }

    pub fn palette(&self) -> UiPalette {
        self.palette
    }

    pub fn selected_task_list_id(&self) -> Option<&str> {
        self.selected_task_list_id.as_deref()
    }

    pub fn calendar_cursor(&self, environment: ProductUiEnvironment) -> DateTime<Utc> {
        self.calendar_cursor.unwrap_or(environment.now)
    }

    pub fn navigate_calendar(&mut self, amount: i32, environment: ProductUiEnvironment) -> bool {
        let Some(next) = CalendarDatePolicy::moving(
            self.calendar_cursor(environment),
            amount,
            self.calendar_mode,
            environment.time_zone,
        ) else {
            return false;
        };
        self.calendar_cursor = Some(next);
        true
    }

    pub fn go_to_today(&mut self, environment: ProductUiEnvironment) {
        self.calendar_cursor = Some(environment.now);
    }

    pub fn select_workspace(&mut self, workspace: ProductWorkspace) {
        self.workspace = workspace;
    }

    fn create_workspace_item(
        &mut self,
        snapshot: &WorkspaceSnapshot,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
    ) {
        if status != WorkspaceUiStatus::Ready {
            return;
        }

        match self.workspace {
            ProductWorkspace::Calendar => self.create_event(snapshot, environment),
            ProductWorkspace::Tasks => self.create_task(snapshot),
        }
    }

    fn create_event(&mut self, snapshot: &WorkspaceSnapshot, environment: ProductUiEnvironment) {
        self.create_event_from_slot(snapshot, environment, None);
    }

    fn create_event_from_slot(
        &mut self,
        snapshot: &WorkspaceSnapshot,
        environment: ProductUiEnvironment,
        slot: Option<CalendarDraftSlot>,
    ) {
        if slot.is_some() && !environment.external_services_enabled {
            return;
        }
        self.prefill_event_draft(snapshot, environment, slot);
    }

    pub(crate) fn prefill_visual_demo_event_from_slot(
        &mut self,
        snapshot: &WorkspaceSnapshot,
        environment: ProductUiEnvironment,
        slot: CalendarDraftSlot,
    ) {
        if self.demo_mode && !self.account_preview && !environment.external_services_enabled {
            self.prefill_event_draft(snapshot, environment, Some(slot));
        }
    }

    fn prefill_event_draft(
        &mut self,
        snapshot: &WorkspaceSnapshot,
        environment: ProductUiEnvironment,
        slot: Option<CalendarDraftSlot>,
    ) {
        let calendar = self
            .selected_calendar_id
            .as_deref()
            .and_then(|id| snapshot.calendars.iter().find(|calendar| calendar.id == id))
            .filter(|calendar| calendar.is_writable())
            .or_else(|| {
                snapshot
                    .calendars
                    .iter()
                    .find(|calendar| calendar.is_writable())
            });
        if slot.is_some() && (calendar.is_none() || self.event_editor.is_some()) {
            return;
        }
        let calendar_time_zone_id = calendar
            .and_then(|calendar| calendar.time_zone_id.clone())
            .unwrap_or_else(|| environment.time_zone.to_string());
        let (start, end, time_zone_id, all_day, error) = match slot {
            Some(CalendarDraftSlot::Timed(instant)) => {
                let zone = environment.time_zone;
                let start = instant.with_timezone(&zone);
                let Some(end) = instant.checked_add_signed(Duration::hours(1)) else {
                    return;
                };
                let end = end.with_timezone(&zone);
                // The editor deliberately rejects a repeated wall-clock value
                // because its minute-only fields cannot distinguish the two offsets.
                let ambiguous = [start, end].into_iter().any(|time| {
                    zone.from_local_datetime(&time.naive_local())
                        .single()
                        .is_none()
                });
                (
                    start.format("%Y-%m-%d %H:%M").to_string(),
                    end.format("%Y-%m-%d %H:%M").to_string(),
                    zone.to_string(),
                    false,
                    ambiguous.then(|| {
                        "Уточните время: этот час повторяется при переводе часов.".to_owned()
                    }),
                )
            }
            Some(CalendarDraftSlot::AllDay(date)) => {
                let date = date.to_string();
                (date.clone(), date, calendar_time_zone_id, true, None)
            }
            None => {
                let calendar_zone = calendar_time_zone_id
                    .parse::<Tz>()
                    .unwrap_or(environment.time_zone);
                let date = environment.now.with_timezone(&calendar_zone).date_naive();
                (
                    format!("{date} 09:00"),
                    format!("{date} 10:00"),
                    calendar_time_zone_id,
                    false,
                    None,
                )
            }
        };
        self.event_editor = Some(EventEditorDraft {
            calendar_id: calendar.map(|calendar| calendar.id.clone()),
            focus_title_on_open: true,
            start,
            end,
            time_zone_id,
            all_day,
            error,
            ..EventEditorDraft::default()
        });
    }

    pub(crate) fn create_task(&mut self, snapshot: &WorkspaceSnapshot) {
        let ordered = self.task_preferences.ordered_boards(&snapshot.task_lists);
        let task_list_id = self
            .selected_task_list_id
            .clone()
            .or_else(|| ordered.first().map(|list| list.id.clone()));
        self.create_task_on_board(task_list_id);
    }

    fn create_task_on_board(&mut self, task_list_id: Option<String>) {
        self.task_editor = Some(TaskEditorDraft {
            task_list_id,
            focus_title_on_open: true,
            ..TaskEditorDraft::default()
        });
    }

    pub fn set_calendar_mode(&mut self, mode: CalendarPresentationMode) {
        self.calendar_mode = mode;
    }

    pub fn set_task_filter(&mut self, filter: TaskWorkspaceFilter) {
        self.task_filter = filter;
    }

    pub fn set_task_presentation(&mut self, presentation: TaskWorkspacePresentation) {
        self.task_presentation = presentation;
        self.task_preferences.set_presentation(presentation);
    }

    pub fn set_task_sort(&mut self, sort: TaskSortMode) {
        self.task_preferences.set_all_tasks_sort_mode(sort);
    }

    pub fn task_preferences(&self) -> &TaskWorkspacePreferences {
        &self.task_preferences
    }

    pub(crate) fn restore_favorite_task_ids(&mut self, favorite_ids: HashSet<String>) {
        self.favorite_task_ids = favorite_ids;
    }

    pub(crate) fn set_task_favorite(&mut self, task_id: &str, favorite: bool) {
        if favorite {
            self.favorite_task_ids.insert(task_id.to_owned());
        } else {
            self.favorite_task_ids.remove(task_id);
        }
    }

    pub(crate) fn is_task_favorite(&self, task_id: &str) -> bool {
        self.favorite_task_ids.contains(task_id)
    }

    pub fn restore_task_preferences(&mut self, preferences: TaskWorkspacePreferences) {
        self.task_presentation = preferences.presentation();
        self.task_preferences = preferences;
    }

    pub fn select_task_list(&mut self, selected: Option<String>) {
        self.selected_task_list_id = selected;
    }

    pub fn set_calendar_search(&mut self, search: String) {
        self.calendar_search = search;
    }

    pub fn set_task_search(&mut self, search: String) {
        self.task_search = search;
    }

    pub fn visible_calendar_ids(&self) -> Option<&HashSet<String>> {
        self.visible_calendar_ids.as_ref()
    }

    pub(crate) fn set_can_create_calendars(&mut self, allowed: bool) {
        self.can_create_calendars = allowed;
    }

    pub(crate) fn calendar_creation_verified(&mut self) {
        self.calendar_creator.verified();
    }

    pub(crate) fn calendar_creation_failed(&mut self, message: impl Into<String>) {
        self.calendar_creator.fail(message);
    }

    pub(crate) fn calendar_creation_verifying(&mut self) {
        self.calendar_creator.verifying();
    }

    pub(crate) fn calendar_creation_is_verifying(&self) -> bool {
        self.calendar_creator.is_verifying()
    }

    /// Restores a saved calendar selection against the current calendar set.
    pub fn restore_visible_calendar_ids(
        &mut self,
        visible_ids: Option<HashSet<String>>,
        snapshot: &WorkspaceSnapshot,
    ) {
        self.visible_calendar_ids = visible_ids;
        self.known_calendar_ids = snapshot
            .calendars
            .iter()
            .map(|calendar| calendar.id.clone())
            .collect();
    }

    /// Draws the workspace and returns actions for the application shell.
    pub fn show(
        &mut self,
        root_ui: &mut egui::Ui,
        snapshot: &WorkspaceSnapshot,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
    ) -> Vec<ProductIntent> {
        let mut intents = Vec::new();
        let pressed_keys = root_ui.ctx().input(|input| {
            input
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        modifiers,
                        ..
                    } => Some((*key, *modifiers)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        });
        if self.startup_preferences_open && !self.settings_open {
            let mut controls = OnboardingControlRects::default();
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(self.palette.canvas))
                .show(root_ui, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            // Keep first-run content below the native window controls.
                            ui.add_space(28.0);
                            controls = self.show_startup_preferences(ui, environment, &mut intents);
                        });
                });
            #[cfg(test)]
            {
                self.onboarding_control_rects = controls;
            }
            #[cfg(not(test))]
            let _ = controls;
            return intents;
        }
        if !self.settings_open
            && matches!(
                status,
                WorkspaceUiStatus::SetupRequired | WorkspaceUiStatus::SigningIn
            )
        {
            let mut controls = OnboardingControlRects::default();
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(self.palette.canvas))
                .show(root_ui, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            // Keep first-run content below the native window controls.
                            ui.add_space(28.0);
                            controls =
                                self.show_google_onboarding(ui, environment, status, &mut intents);
                        });
                });
            #[cfg(test)]
            {
                self.onboarding_control_rects = controls;
            }
            #[cfg(not(test))]
            let _ = controls;
            return intents;
        }
        self.show_sidebar(root_ui, snapshot, status, &mut intents);
        self.show_toolbar(root_ui, environment, status, &mut intents);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(if self.workspace == ProductWorkspace::Tasks {
                        self.palette.canvas
                    } else {
                        self.palette.surface
                    })
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show(root_ui, |ui| match self.workspace {
                ProductWorkspace::Calendar => {
                    self.show_calendar(ui, snapshot, environment, status, &mut intents)
                }
                ProductWorkspace::Tasks => {
                    self.show_tasks(ui, snapshot, environment, status, &mut intents)
                }
            });
        if self.app_feedback_open {
            return Vec::new();
        }
        if self.settings_open {
            // Modal backdrop blocks clicks in the workspace; discard any
            // previously queued background intent while settings owns input.
            intents.clear();
            self.show_settings_sheet(root_ui.ctx(), environment, &mut intents);
            return intents;
        }
        if self.calendar_creator.is_open() {
            intents.clear();
            if let Some(intent) = self.calendar_creator.show(
                root_ui.ctx(),
                environment.time_zone.name(),
                self.can_create_calendars && environment.external_services_enabled,
                self.sign_in_available && environment.external_services_enabled,
                status == WorkspaceUiStatus::Ready,
            ) {
                intents.push(intent);
            }
            return intents;
        }
        if self.completed_delete_confirmation.is_some() {
            intents.clear();
            self.show_completed_task_delete_confirmation(root_ui.ctx(), snapshot, &mut intents);
            return intents;
        }
        if self.event_editor.is_some() {
            intents.clear();
            self.show_event_editor(root_ui.ctx(), snapshot, environment, status, &mut intents);
            return intents;
        }
        if self.task_editor.is_some() {
            intents.clear();
            self.show_task_editor(root_ui.ctx(), snapshot, environment, status, &mut intents);
            return intents;
        }
        if self.task_list_editor.is_some() {
            intents.clear();
            self.show_task_list_editor(root_ui.ctx(), snapshot, status, &mut intents);
            return intents;
        }
        self.route_workspace_shortcuts(
            root_ui.ctx(),
            &pressed_keys,
            snapshot,
            environment,
            status,
            &mut intents,
        );
        intents
    }

    fn show_google_onboarding(
        &mut self,
        ui: &mut egui::Ui,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) -> OnboardingControlRects {
        let mut controls = OnboardingControlRects::default();
        ui.vertical_centered(|ui| {
            ui.set_max_width(640.0);
            ui.add_space(28.0);
            ui.label(
                RichText::new("Шаг 1 из 2")
                    .small()
                    .color(self.palette.text_secondary),
            );
            ui.add_space(8.0);
            ui.add(
                egui::ProgressBar::new(0.5)
                    .desired_width(190.0)
                    .text(" "),
            );
            ui.add_space(22.0);
            ui.heading(
                RichText::new("Войдите в Google")
                    .size(30.0)
                    .color(self.palette.text_primary),
            );
            ui.label(
                RichText::new(
                    "Чтобы показывать ваши события и задачи, g-calendar подключится к аккаунту Google.",
                )
                .color(self.palette.text_secondary),
            );
            ui.add_space(18.0);
            integration_permission_card(
                ui,
                &self.palette,
                Icon::Calendar,
                "Календари",
                "Просмотр и управление событиями в приложении.",
            );
            ui.add_space(10.0);
            integration_permission_card(
                ui,
                &self.palette,
                Icon::Tasks,
                "Задачи",
                "Просмотр и изменение задач в одном месте.",
            );
            ui.add_space(20.0);
            let sign_in = ui.add_enabled(
                environment.external_services_enabled
                    && self.sign_in_available
                    && status == WorkspaceUiStatus::SetupRequired,
                egui::Button::new("Войти через Google").min_size(egui::vec2(260.0, 44.0)),
            );
            controls.sign_in = sign_in.rect;
            if sign_in.clicked() && environment.external_services_enabled {
                intents.push(ProductIntent::SignIn);
            }
            if status == WorkspaceUiStatus::SigningIn {
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    crate::ui_controls::busy_spinner(ui, self.palette, 16.0, "Вход в Google");
                    ui.label(&self.onboarding_status);
                    let cancel = ui.add_enabled(
                        environment.external_services_enabled,
                        egui::Button::new("Отменить"),
                    );
                    controls.cancel_sign_in = cancel.rect;
                    if cancel.clicked() && environment.external_services_enabled {
                        intents.push(ProductIntent::CancelSignIn);
                    }
                });
            } else {
                ui.add_space(14.0);
                ui.label(
                    RichText::new(&self.onboarding_status)
                        .small()
                        .color(self.palette.text_secondary),
                );
            }
            ui.add_space(14.0);
            ui.label(
                RichText::new(
                    "Пароль вводится на стороне Google. Доступ можно отозвать в настройках аккаунта.",
                )
                .small()
                .color(self.palette.text_secondary),
            );
            ui.add_space(12.0);
            let open_settings = ui.add_enabled(
                environment.external_services_enabled,
                egui::Button::new("Настроить другой способ подключения").frame(false),
            );
            controls.open_settings = open_settings.rect;
            if open_settings.clicked() && environment.external_services_enabled {
                intents.push(ProductIntent::OpenSettings);
            }
        });
        controls
    }

    fn show_startup_preferences(
        &mut self,
        ui: &mut egui::Ui,
        environment: ProductUiEnvironment,
        intents: &mut Vec<ProductIntent>,
    ) -> OnboardingControlRects {
        let mut controls = OnboardingControlRects::default();
        ui.vertical_centered(|ui| {
            ui.set_max_width(560.0);
            ui.add_space(24.0);
            ui.label(
                RichText::new("Шаг 2 из 2")
                    .small()
                    .color(self.palette.text_secondary),
            );
            ui.add_space(8.0);
            ui.add(
                egui::ProgressBar::new(1.0)
                    .desired_width(190.0)
                    .text(" "),
            );
            ui.add_space(16.0);
            let (icon, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
            paint_icon(ui.painter(), icon, Icon::Check, self.palette.accent);
            ui.heading(
                RichText::new("Почти готово")
                    .size(30.0)
                    .color(self.palette.text_primary),
            );
            ui.label(
                RichText::new(
                    "Настройте g-calendar под себя. Эти параметры всегда можно изменить в настройках.",
                )
                .color(self.palette.text_secondary),
            );
            ui.add_space(20.0);

            let mut automatic_updates = self.automatic_updates_enabled;
            let update_toggle = crate::ui_controls::checkbox(
                ui, self.palette, &mut automatic_updates, "Включить автообновление",
                environment.external_services_enabled && self.updater_available,
            );
            controls.startup_updates = update_toggle.rect;
            if update_toggle.changed() && environment.external_services_enabled {
                intents.push(ProductIntent::SetAutomaticUpdatesEnabled(automatic_updates));
            }
            ui.label(
                RichText::new("Находим новые версии на GitHub, скачиваем и устанавливаем при завершении приложения.")
                    .small()
                    .color(self.palette.text_secondary),
            );
            ui.add_space(14.0);

            let mut launch_at_startup = self.login_at_startup_enabled;
            let login_toggle = crate::ui_controls::checkbox(
                ui, self.palette, &mut launch_at_startup, "Запускать при входе в систему",
                environment.external_services_enabled && self.login_item_available && !self.login_item_updating,
            );
            controls.startup_login_item = login_toggle.rect;
            if login_toggle.changed() && environment.external_services_enabled {
                intents.push(ProductIntent::SetLoginAtStartup(launch_at_startup));
            }
            ui.label(
                RichText::new(&self.login_item_status)
                    .small()
                    .color(self.palette.text_secondary),
            );
            if self.login_item_approval_required {
                let open_settings = ui.add_enabled(
                    environment.external_services_enabled,
                    egui::Button::new("Открыть настройки macOS"),
                );
                if open_settings.clicked() && environment.external_services_enabled {
                    intents.push(ProductIntent::OpenLoginItemSettings);
                }
            }
            ui.label(
                RichText::new("Календарь будет под рукой сразу после входа в macOS.")
                    .small()
                    .color(self.palette.text_secondary),
            );
            ui.add_space(18.0);
            let complete = ui.add_enabled(
                !self.login_item_updating,
                egui::Button::new("Начать работу").min_size(egui::vec2(280.0, 42.0)),
            );
            controls.startup_complete = complete.rect;
            if complete.clicked() {
                intents.push(ProductIntent::CompleteStartupPreferences);
            }
            ui.add_space(10.0);
            ui.label(
                RichText::new(&self.app_version_description)
                    .small()
                    .color(self.palette.text_secondary),
            );
        });
        controls
    }

    fn route_workspace_shortcuts(
        &mut self,
        context: &egui::Context,
        pressed_keys: &[(egui::Key, egui::Modifiers)],
        snapshot: &WorkspaceSnapshot,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) {
        if context.text_edit_focused() {
            return;
        }

        for &(key, modifiers) in pressed_keys {
            for action in WorkspaceShortcutAction::ALL {
                let binding = self.shortcut_settings.binding(action);
                let Some((expected_key, implicit_shift)) = workspace_shortcut_key(&binding.key)
                else {
                    continue;
                };
                if key != expected_key
                    || !workspace_shortcut_modifiers_match(modifiers, &binding, implicit_shift)
                {
                    continue;
                }

                self.dispatch_workspace_action(action, snapshot, environment, status, intents);
                break;
            }
        }
    }

    pub(crate) fn workspace_action_enabled(
        &self,
        action: WorkspaceShortcutAction,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
    ) -> bool {
        if self.has_modal()
            || self.app_feedback_open
            || self.startup_preferences_open
            || matches!(
                status,
                WorkspaceUiStatus::SetupRequired | WorkspaceUiStatus::SigningIn
            )
        {
            return false;
        }
        match action {
            WorkspaceShortcutAction::Refresh => environment.external_services_enabled,
            WorkspaceShortcutAction::NewItem => {
                status == WorkspaceUiStatus::Ready && environment.external_services_enabled
            }
            _ => true,
        }
    }

    pub(crate) fn has_modal(&self) -> bool {
        self.settings_open
            || self.task_editor.is_some()
            || self.task_list_editor.is_some()
            || self.event_editor.is_some()
            || self.calendar_creator.is_open()
            || self.completed_delete_confirmation.is_some()
    }

    pub(crate) fn set_app_feedback_open(&mut self, open: bool) {
        self.app_feedback_open = open;
    }

    pub(crate) fn dispatch_workspace_action(
        &mut self,
        action: WorkspaceShortcutAction,
        snapshot: &WorkspaceSnapshot,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) {
        if !self.workspace_action_enabled(action, environment, status) {
            return;
        }

        match action {
            WorkspaceShortcutAction::Search => self.search_focus_requested = true,
            WorkspaceShortcutAction::Today => {
                self.go_to_today(environment);
                intents.push(ProductIntent::GoToToday);
            }
            WorkspaceShortcutAction::NewItem => {
                self.create_workspace_item(snapshot, environment, status);
            }
            WorkspaceShortcutAction::Refresh => intents.push(ProductIntent::Refresh),
            WorkspaceShortcutAction::Calendar => {
                self.select_workspace(ProductWorkspace::Calendar);
                intents.push(ProductIntent::SelectWorkspace(ProductWorkspace::Calendar));
            }
            WorkspaceShortcutAction::Tasks => {
                self.select_workspace(ProductWorkspace::Tasks);
                intents.push(ProductIntent::SelectWorkspace(ProductWorkspace::Tasks));
            }
            WorkspaceShortcutAction::PreviousPeriod => {
                self.navigate_calendar(-1, environment);
                intents.push(ProductIntent::NavigateCalendar { amount: -1 });
            }
            WorkspaceShortcutAction::NextPeriod => {
                self.navigate_calendar(1, environment);
                intents.push(ProductIntent::NavigateCalendar { amount: 1 });
            }
            WorkspaceShortcutAction::ToggleSidebar => {
                self.sidebar_visible = !self.sidebar_visible;
            }
        }
    }

    fn show_settings_sheet(
        &mut self,
        context: &egui::Context,
        environment: ProductUiEnvironment,
        intents: &mut Vec<ProductIntent>,
    ) {
        if self.google_sign_out_confirmation {
            if self.can_show_google_sign_out(environment) {
                let (confirmed, cancelled, _) = ui_dialog::confirm_delete(
                    context,
                    "google-sign-out-confirmation",
                    "Выйти из аккаунта Google?",
                    "Календари и задачи перестанут синхронизироваться в этом приложении. Вход в других приложениях сохранится.",
                    "Выйти",
                    true,
                );
                if confirmed {
                    intents.push(ProductIntent::SignOut);
                }
                if confirmed || cancelled {
                    self.google_sign_out_confirmation = false;
                }
                return;
            }
            self.google_sign_out_confirmation = false;
        }

        let viewport = context.content_rect();
        let available = viewport.size();
        let is_support = self.support_open;
        let (max_width, max_height, title) = if is_support {
            (414.0, 470.0, "Поддержать автора")
        } else {
            (620.0, 720.0, "Настройки")
        };
        let content_width = (available.x - 68.0).clamp(240.0, max_width);
        let shell_height = (available.y - 32.0).clamp(260.0, max_height);
        // Stable shell while a document scrolls; the support page deliberately
        // uses a more compact shell than the long settings document.
        let body_height = shell_height - 30.0 - 2.0 - 34.0 - ui_dialog::ACTION_HEIGHT - 26.0;
        let shell_size = egui::vec2(content_width + 42.0, shell_height);
        let mut close = false;
        let modal_id = egui::Id::unique(if is_support {
            "product-support-sheet"
        } else {
            "product-settings-sheet"
        });
        let modal = ui_dialog::styled_modal(
            context,
            modal_id,
            egui::Area::new(modal_id)
                .kind(egui::UiKind::Modal)
                .sense(egui::Sense::hover())
                .order(egui::Order::Foreground)
                .fixed_pos(viewport.center() - shell_size / 2.0)
                .default_size(shell_size),
            egui::Margin::symmetric(20, 15),
        )
        .show(context, |ui| {
            ui.set_width(content_width);
            ui.spacing_mut().item_spacing.y = 2.0;
            let (title_rect, title_response) =
                ui.allocate_exact_size(egui::vec2(content_width, 34.0), egui::Sense::hover());
            title_response
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, title));
            let title_painter = ui.painter_at(title_rect);
            let caption = title_painter.layout_no_wrap(
                title.to_owned(),
                ui_font(TextRole::Title),
                self.palette.text_primary,
            );
            let x = if is_support {
                title_rect.center().x - caption.size().x / 2.0
            } else {
                title_rect.left()
            };
            title_painter.galley(
                egui::pos2(x, title_rect.center().y - caption.size().y / 2.0),
                caption,
                self.palette.text_primary,
            );
            ui.add_space(6.0);
            ui.allocate_ui_with_layout(
                egui::vec2(content_width, body_height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt(if is_support {
                            "product-settings-support"
                        } else {
                            "product-settings-body"
                        })
                        .max_height(body_height)
                        .min_scrolled_height(body_height)
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .show(ui, |ui| {
                            // The document has its own normal card line spacing.
                            ui.spacing_mut().item_spacing.y = 6.0;
                            self.show_settings_contents(ui, environment, intents, false);
                        });
                },
            );
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            ui.allocate_ui_with_layout(
                egui::vec2(content_width, ui_dialog::ACTION_HEIGHT),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    (close, _) = ui_dialog::action_row(
                        ui,
                        |ui| ui_dialog::primary_button(ui, "Готово", true).clicked(),
                        |ui| {
                            if is_support {
                                if ui_dialog::dismiss_button(ui, "К настройкам", true).clicked()
                                {
                                    self.support_open = false;
                                    self.support_status = None;
                                }
                            } else {
                                self.show_support_button(ui, intents);
                            }
                        },
                    );
                },
            );
        });
        if close
            || (!self.google_sign_out_confirmation
                && is_support == self.support_open
                && modal.should_close())
        {
            self.settings_open = false;
            self.support_open = false;
            self.google_sign_out_confirmation = false;
        }
    }

    fn show_settings_contents(
        &mut self,
        ui: &mut egui::Ui,
        environment: ProductUiEnvironment,
        intents: &mut Vec<ProductIntent>,
        inline_header_and_footer: bool,
    ) -> SettingsControlRects {
        use crate::ui_controls::{ActionStyle, action, checkbox, radio_value};

        if self.support_open {
            self.show_support_contents(ui, intents);
            return SettingsControlRects::default();
        }
        let mut dark_appearance = egui::Rect::NOTHING;
        let mut sunday_week_start = egui::Rect::NOTHING;
        let mut gws_transport = egui::Rect::NOTHING;
        let mut gws_path_check = egui::Rect::NOTHING;
        let mut updater_controls = UpdaterSettingsControlRects::default();
        if inline_header_and_footer {
            ui.add_space(8.0);
            ui.label(ui_text(TextRole::Title, "Настройки").color(self.palette.text_primary));
            ui.add_space(8.0);
        }
        settings_card(ui, self.palette, |ui| {
            self.show_google_transport_settings(
                ui,
                environment,
                intents,
                &mut gws_transport,
                &mut gws_path_check,
            );
        });
        ui.add_space(8.0);
        let (diagnostics_enabled_rect, diagnostics_open_folder_rect, diagnostics_clear_rect) =
            settings_card(ui, self.palette, |ui| {
                ui.label(
                    ui_text(TextRole::Section, "Диагностика и логи")
                        .strong()
                        .color(self.palette.text_primary),
                );
                ui.label(
                    RichText::new(concat!(
                        "Логи не отправляются разработчику и не используются для аналитики. ",
                        "Их можно приложить при обращении с проблемой. ",
                        "Хранятся до 7 дней, занимают не более 4 МБ; ",
                        "названия событий, задач и данные входа не записываются.",
                    ))
                    .small()
                    .color(self.palette.text_secondary),
                );
                let mut diagnostics_enabled = self.diagnostics_enabled;
                let diagnostics_toggle = checkbox(
                    ui,
                    self.palette,
                    &mut diagnostics_enabled,
                    "Сохранять логи на этом Mac",
                    true,
                );
                let diagnostics_enabled_rect = diagnostics_toggle.rect;
                if diagnostics_toggle.changed() {
                    intents.push(ProductIntent::SetDiagnosticsEnabled(diagnostics_enabled));
                }
                let (diagnostics_open_folder_rect, diagnostics_clear_rect) = ui
                    .horizontal_wrapped(|ui| {
                        let open_folder = action(
                            ui,
                            self.palette,
                            "Открыть папку логов",
                            ActionStyle::Secondary,
                            true,
                        );
                        if open_folder.clicked() {
                            intents.push(ProductIntent::OpenDiagnosticsFolder);
                        }
                        let clear = action(
                            ui,
                            self.palette,
                            "Очистить логи",
                            ActionStyle::Secondary,
                            true,
                        );
                        if clear.clicked() {
                            intents.push(ProductIntent::ClearDiagnostics);
                        }
                        (open_folder.rect, clear.rect)
                    })
                    .inner;
                ui.label(
                    RichText::new(&self.diagnostics_status)
                        .small()
                        .color(self.palette.text_secondary),
                );
                (
                    diagnostics_enabled_rect,
                    diagnostics_open_folder_rect,
                    diagnostics_clear_rect,
                )
            })
            .inner;
        ui.add_space(8.0);
        settings_card(ui, self.palette, |ui| {
            ui.label(
                ui_text(TextRole::Section, "Внешний вид")
                    .strong()
                    .color(self.palette.text_primary),
            );
            ui.horizontal_wrapped(|ui| {
                let mut appearance = environment.appearance;
                for (value, label) in [
                    (AppearancePreference::System, "Система"),
                    (AppearancePreference::Light, "Светлая"),
                    (AppearancePreference::Dark, "Тёмная"),
                ] {
                    let response =
                        radio_value(ui, self.palette, &mut appearance, value, label, true);
                    if value == AppearancePreference::Dark {
                        dark_appearance = response.rect;
                    }
                    if response.changed() {
                        intents.push(ProductIntent::SetAppearance(value));
                    }
                }
            });
        });
        ui.add_space(8.0);
        settings_card(ui, self.palette, |ui| {
            ui.label(
                ui_text(TextRole::Section, "Календарь · начало недели")
                    .strong()
                    .color(self.palette.text_primary),
            );
            ui.horizontal_wrapped(|ui| {
                let mut week_start = environment.calendar_week_start;
                for (value, label) in [
                    (CalendarWeekStart::Monday, "Понедельник"),
                    (CalendarWeekStart::Sunday, "Воскресенье"),
                    (CalendarWeekStart::System, "Как в системе"),
                ] {
                    let response =
                        radio_value(ui, self.palette, &mut week_start, value, label, true);
                    if value == CalendarWeekStart::Sunday {
                        sunday_week_start = response.rect;
                    }
                    if response.changed() {
                        intents.push(ProductIntent::SetCalendarWeekStart(value));
                    }
                }
            });
        });
        ui.add_space(8.0);
        let automatic_notifications = settings_card(ui, self.palette, |ui| {
            ui.label(
                ui_text(TextRole::Section, "Уведомления")
                    .strong()
                    .color(self.palette.text_primary),
            );
            ui.add_space(6.0);
            let mut enabled = self.automatic_notifications_enabled;
            let response = checkbox(
                ui,
                self.palette,
                &mut enabled,
                "Автоматические уведомления о событиях",
                environment.external_services_enabled,
            );
            if response.changed() && environment.external_services_enabled {
                intents.push(ProductIntent::SetAutomaticNotificationsEnabled(enabled));
            }
            ui.label(
                RichText::new(&self.automatic_notifications_status)
                    .small()
                    .color(self.palette.text_secondary),
            );
            match &self.notification_status {
                NotificationStatusDisplay::Loading => {
                    ui.label(
                        RichText::new("Проверяем настройки уведомлений macOS…")
                            .small()
                            .color(self.palette.text_secondary),
                    );
                }
                NotificationStatusDisplay::Ready(status) => {
                    for line in Self::notification_status_lines(status) {
                        ui.label(
                            RichText::new(line)
                                .small()
                                .color(self.palette.text_secondary),
                        );
                    }
                }
                NotificationStatusDisplay::Failed => {
                    ui.label(
                        RichText::new("Не удалось получить статус уведомлений.")
                            .small()
                            .color(self.palette.text_secondary),
                    );
                }
            }
            if action(
                ui,
                self.palette,
                "Обновить статус уведомлений",
                ActionStyle::Secondary,
                true,
            )
            .clicked()
            {
                intents.push(ProductIntent::RefreshNotificationStatus);
            }
            response.rect
        })
        .inner;
        ui.add_space(8.0);
        settings_card(ui, self.palette, |ui| {
            self.show_updater_settings(ui, environment, intents, &mut updater_controls);
        });
        ui.add_space(8.0);
        settings_card(ui, self.palette, |ui| {
            self.show_shortcut_settings(ui, intents);
        });
        let open_support = if inline_header_and_footer {
            ui.add_space(8.0);
            self.show_support_button(ui, intents).rect
        } else {
            egui::Rect::NOTHING
        };
        SettingsControlRects {
            automatic_notifications,
            diagnostics_enabled: diagnostics_enabled_rect,
            diagnostics_open_folder: diagnostics_open_folder_rect,
            diagnostics_clear: diagnostics_clear_rect,
            dark_appearance,
            sunday_week_start,
            gws_transport,
            gws_path_check,
            automatic_updates: updater_controls.automatic_updates,
            check_updates: updater_controls.check_updates,
            login_at_startup: updater_controls.login_at_startup,
            open_login_item_settings: updater_controls.open_login_item_settings,
            open_support,
        }
    }

    pub(crate) fn open_visual_support(&mut self) {
        self.support_open = true;
        self.support_status = None;
    }

    fn show_support_button(
        &mut self,
        ui: &mut egui::Ui,
        intents: &mut Vec<ProductIntent>,
    ) -> egui::Response {
        let support = icon_text_button(
            ui,
            self.palette,
            Icon::Heart,
            "Поддержать автора",
            false,
            true,
        );
        if support.clicked() {
            self.support_open = true;
            self.support_status = None;
            intents.push(ProductIntent::OpenSupport);
        }
        support
    }

    fn show_google_transport_settings(
        &mut self,
        ui: &mut egui::Ui,
        environment: ProductUiEnvironment,
        intents: &mut Vec<ProductIntent>,
        gws_rect: &mut egui::Rect,
        check_path_rect: &mut egui::Rect,
    ) {
        use crate::ui_controls::{ActionStyle, action, radio_value};

        ui.label(ui_text(TextRole::Section, "Подключение Google").color(self.palette.text_primary));
        ui.label(
            RichText::new(match self.google_transport {
                ProductTransport::GoogleRest => "Используется подключение аккаунта Google.",
                ProductTransport::Gws => "Используется дополнительный способ gws.",
            })
            .small()
            .color(self.palette.text_secondary),
        );
        ui.horizontal_wrapped(|ui| {
            let mut selected = self.google_transport;
            let google = radio_value(
                ui,
                self.palette,
                &mut selected,
                ProductTransport::GoogleRest,
                "Google",
                environment.external_services_enabled,
            );
            if google.changed() && environment.external_services_enabled {
                intents.push(ProductIntent::SetGoogleTransport(
                    ProductTransport::GoogleRest,
                ));
            }
            let gws = radio_value(
                ui,
                self.palette,
                &mut selected,
                ProductTransport::Gws,
                "gws",
                environment.external_services_enabled,
            );
            *gws_rect = gws.rect;
            if gws.changed() && environment.external_services_enabled {
                intents.push(ProductIntent::SetGoogleTransport(ProductTransport::Gws));
            }
        });
        if self.google_transport == ProductTransport::Gws {
            ui.add_space(6.0);
            ui.label(
                RichText::new("Оставьте путь пустым для безопасного поиска gws. Приложение проверяет только исполняемый файл и не читает и не показывает OAuth-данные.")
                    .small()
                    .color(self.palette.text_secondary),
            );
            ui.add_enabled_ui(environment.external_services_enabled, |ui| {
                ui.add(
                    ui_dialog::text_field(&mut self.gws_executable_path_draft, self.palette)
                        .hint_text("Например, /opt/homebrew/bin/gws")
                        .desired_width(420.0_f32.min(ui.available_width())),
                );
                let check = action(
                    ui,
                    self.palette,
                    "Проверить и сохранить путь",
                    ActionStyle::Secondary,
                    true,
                );
                *check_path_rect = check.rect;
                if check.clicked() {
                    let path = self.gws_executable_path_draft.trim().to_owned();
                    intents.push(ProductIntent::SetGwsExecutablePath(path));
                    intents.push(ProductIntent::CheckGwsExecutable);
                }
            });
        }
        if self.can_show_google_sign_out(environment)
            && action(ui, self.palette, "Выйти", ActionStyle::Secondary, true).clicked()
        {
            self.google_sign_out_confirmation = true;
        }
        ui.label(
            RichText::new(&self.google_transport_status)
                .small()
                .color(self.palette.text_secondary),
        );
    }

    fn show_updater_settings(
        &mut self,
        ui: &mut egui::Ui,
        environment: ProductUiEnvironment,
        intents: &mut Vec<ProductIntent>,
        controls: &mut UpdaterSettingsControlRects,
    ) {
        use crate::ui_controls::{ActionStyle, action, checkbox};

        ui.label(
            ui_text(TextRole::Section, "Обновления приложения").color(self.palette.text_primary),
        );
        ui.label(
            RichText::new(&self.app_version_description)
                .small()
                .color(self.palette.text_secondary),
        );
        let mut enabled = self.automatic_updates_enabled;
        let automatic = checkbox(
            ui,
            self.palette,
            &mut enabled,
            "Включить автообновление",
            environment.external_services_enabled && self.updater_available,
        );
        controls.automatic_updates = automatic.rect;
        if automatic.changed() && environment.external_services_enabled {
            intents.push(ProductIntent::SetAutomaticUpdatesEnabled(enabled));
        }
        ui.label(
            RichText::new("Новые версии с GitHub скачиваются автоматически и устанавливаются при завершении приложения.")
                .small()
                .color(self.palette.text_secondary),
        );
        let check = action(
            ui,
            self.palette,
            "Проверить обновления…",
            ActionStyle::Secondary,
            environment.external_services_enabled
                && self.updater_available
                && self.updater_can_check,
        );
        controls.check_updates = check.rect;
        if check.clicked() && environment.external_services_enabled {
            intents.push(ProductIntent::CheckForUpdates);
        }
        ui.label(
            RichText::new(&self.updater_status)
                .small()
                .color(self.palette.text_secondary),
        );

        ui.add_space(12.0);
        ui.label(ui_text(TextRole::Section, "Запуск при входе").color(self.palette.text_primary));
        let mut launch_at_startup = self.login_at_startup_enabled;
        let login = checkbox(
            ui,
            self.palette,
            &mut launch_at_startup,
            "Запускать при входе в систему",
            environment.external_services_enabled
                && self.login_item_available
                && !self.login_item_updating,
        );
        controls.login_at_startup = login.rect;
        if login.changed() && environment.external_services_enabled {
            intents.push(ProductIntent::SetLoginAtStartup(launch_at_startup));
        }
        ui.label(
            RichText::new(&self.login_item_status)
                .small()
                .color(self.palette.text_secondary),
        );
        if self.login_item_approval_required {
            let settings = action(
                ui,
                self.palette,
                "Открыть настройки macOS",
                ActionStyle::Secondary,
                environment.external_services_enabled,
            );
            controls.open_login_item_settings = settings.rect;
            if settings.clicked() && environment.external_services_enabled {
                intents.push(ProductIntent::OpenLoginItemSettings);
            }
        }
    }

    fn show_support_contents(&mut self, ui: &mut egui::Ui, intents: &mut Vec<ProductIntent>) {
        use crate::ui_controls::{segmented_width, sliding_segments};

        let palette = self.palette;
        ui.vertical_centered(|ui| {
            ui.label(
                ui_text(
                    TextRole::Body,
                    "Спасибо, что помогаете развивать g-calendar.",
                )
                .color(palette.text_secondary),
            );
            ui.add_space(5.0);
            let providers = SupportProvider::ALL.map(|provider| (provider, provider.title()));
            let width = segmented_width(ui, &providers).min(ui.available_width());
            ui.allocate_ui_with_layout(
                egui::vec2(width, 34.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    if let Some(provider) = sliding_segments(
                        ui,
                        "support-provider",
                        palette,
                        &providers,
                        self.support_provider,
                    ) {
                        self.support_provider = provider;
                        self.support_status = None;
                    }
                },
            );
            ui.add_space(5.0);

            let provider = self.support_provider;
            let (qr_asset, logo_asset, logo_size) = match provider {
                SupportProvider::CloudTips => (
                    SupportImage::CloudTipsQr,
                    SupportImage::CloudTipsLogo,
                    egui::vec2(122.0, 27.0),
                ),
                SupportProvider::Boosty => (
                    SupportImage::BoostyQr,
                    SupportImage::BoostyLogo,
                    egui::vec2(24.0, 28.0),
                ),
            };
            let qr_texture = self.support_texture(ui.ctx(), qr_asset);
            let logo_texture = self.support_texture(ui.ctx(), logo_asset);
            let qr_side = (ui.available_width() - 24.0).clamp(100.0, 170.0);
            ui.allocate_ui_with_layout(
                egui::vec2(qr_side + 24.0, qr_side + 56.0),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    egui::Frame::new()
                        .fill(Color32::WHITE)
                        .corner_radius(12)
                        .stroke(egui::Stroke::new(1.0, palette.divider))
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(qr_side);
                            ui.vertical_centered(|ui| {
                                if let Some(texture) = &qr_texture {
                                    ui.add(
                                        egui::Image::new((
                                            texture.id(),
                                            egui::Vec2::splat(qr_side),
                                        ))
                                        .alt_text(format!("QR-код {}", provider.title())),
                                    );
                                } else {
                                    ui.label(
                                        ui_text(
                                            TextRole::Meta,
                                            "QR-код недоступен. Откройте страницу по кнопке.",
                                        )
                                        .color(Color32::from_rgb(53, 61, 72)),
                                    );
                                }
                                if let Some(texture) = &logo_texture {
                                    ui.add(
                                        egui::Image::new((texture.id(), logo_size))
                                            .alt_text(provider.title()),
                                    );
                                } else {
                                    ui.label(
                                        ui_text(TextRole::Emphasis, provider.title())
                                            .color(Color32::from_rgb(53, 61, 72)),
                                    );
                                }
                            });
                        });
                },
            );
            ui.add_space(3.0);
            let open_label = format!("Открыть {}", provider.title());
            let copy_label = "Скопировать ссылку";
            let action_width = [open_label.as_str(), copy_label]
                .into_iter()
                .map(|label| ui_dialog::action_width(ui, label))
                .sum::<f32>()
                + 18.0;
            ui.allocate_ui_with_layout(
                egui::vec2(
                    action_width.min(ui.available_width()),
                    ui_dialog::ACTION_HEIGHT,
                ),
                egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                |ui| {
                    let open = ui_dialog::primary_button(ui, &open_label, true);
                    if open.clicked() {
                        intents.push(ProductIntent::OpenSupportPage(provider));
                    }
                    let copy = icon_text_button(ui, palette, Icon::Copy, copy_label, false, true);
                    if copy.clicked() {
                        intents.push(ProductIntent::CopySupportLink(provider));
                    }
                },
            );
            if let Some(status) = &self.support_status {
                ui.label(ui_text(TextRole::Meta, status).color(palette.text_secondary));
            }
        });
    }

    fn show_shortcut_settings(&mut self, ui: &mut egui::Ui, intents: &mut Vec<ProductIntent>) {
        use crate::ui_controls::{self, ActionStyle, checkbox};

        ui.label(ui_text(TextRole::Section, "Горячие клавиши").color(self.palette.text_primary));
        ui.label(
            RichText::new("Укажите латинскую клавишу и модификаторы, затем нажмите «Применить». Изменения сохраняются сразу. ⌘Q, Return, Escape и стрелки остаются стандартными.")
                .small()
                .color(self.palette.text_secondary),
        );

        #[cfg(test)]
        {
            self.shortcut_apply_rects.clear();
            self.shortcut_reset_rect = egui::Rect::NOTHING;
        }

        for action in WorkspaceShortcutAction::ALL {
            let mut draft = self
                .shortcut_drafts
                .get(&action)
                .cloned()
                .unwrap_or_else(|| self.shortcut_settings.binding(action));
            ui.add_space(8.0);
            ui.label(
                RichText::new(action.title())
                    .strong()
                    .color(self.palette.text_primary),
            );

            let (apply_clicked, _apply_rect) = ui
                .horizontal_wrapped(|ui| {
                    ui.label(format!("Клавиша: {}", action.title()));
                    ui.add(
                        ui_dialog::text_field(&mut draft.key, self.palette)
                            .hint_text("Клавиша")
                            .desired_width(48.0),
                    );

                    for (symbol, name, value) in [
                        ("⌘", "Command", &mut draft.command),
                        ("⌥", "Option", &mut draft.option),
                        ("⌃", "Control", &mut draft.control),
                        ("⇧", "Shift", &mut draft.shift),
                    ] {
                        let response = checkbox(ui, self.palette, value, symbol, true);
                        response.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::Role::CheckBox,
                                ui.is_enabled(),
                                *value,
                                format!("{name}: {}", action.title()),
                            )
                        });
                    }

                    let apply = ui_controls::action(
                        ui,
                        self.palette,
                        "Применить",
                        ActionStyle::Secondary,
                        true,
                    );
                    (apply.clicked(), apply.rect)
                })
                .inner;
            self.shortcut_drafts.insert(action, draft.clone());

            #[cfg(test)]
            self.shortcut_apply_rects.insert(action, _apply_rect);

            if apply_clicked {
                let mut candidate = self.shortcut_settings.clone();
                if let Some(problem) = candidate.update(draft, action) {
                    self.shortcut_errors.insert(action, problem);
                } else {
                    self.shortcut_errors.remove(&action);
                    intents.push(ProductIntent::SaveWorkspaceShortcutBinding {
                        action,
                        binding: candidate.binding(action),
                    });
                }
            }

            if let Some(error) = self.shortcut_errors.get(&action) {
                ui.colored_label(Color32::from_rgb(180, 35, 24), error);
            }
        }

        ui.add_space(8.0);
        let reset = ui_controls::action(
            ui,
            self.palette,
            "Сбросить горячие клавиши",
            ActionStyle::Secondary,
            true,
        );
        #[cfg(test)]
        {
            self.shortcut_reset_rect = reset.rect;
        }
        if reset.clicked() {
            intents.push(ProductIntent::ResetWorkspaceShortcuts);
        }
    }

    fn support_texture(
        &mut self,
        context: &egui::Context,
        asset: SupportImage,
    ) -> Option<egui::TextureHandle> {
        if let std::collections::hash_map::Entry::Vacant(entry) =
            self.support_textures.0.entry(asset)
        {
            let decoded = image::load_from_memory(asset.bytes()).ok()?.to_rgba8();
            let dimensions = decoded.dimensions();
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [dimensions.0 as usize, dimensions.1 as usize],
                decoded.as_raw(),
            );
            let texture =
                context.load_texture(asset.cache_key(), image, egui::TextureOptions::NEAREST);
            entry.insert(texture);
        }
        self.support_textures.0.get(&asset).cloned()
    }

    fn notification_status_lines(status: &NotificationStatus) -> [String; 5] {
        let authorization = match status.authorization {
            NotificationAuthorization::Authorized => "Уведомления разрешены.",
            NotificationAuthorization::Denied => {
                "Уведомления отключены. Разрешите их для g-calendar в настройках macOS."
            }
            NotificationAuthorization::NotDetermined => {
                "Разрешение на уведомления ещё не запрошено."
            }
            NotificationAuthorization::Provisional => "Разрешены тихие уведомления.",
            NotificationAuthorization::Ephemeral => "Уведомления разрешены временно.",
            NotificationAuthorization::Unknown => {
                "Статус разрешения неизвестен. Обновите статус позже."
            }
        };
        let setting_label = |setting| match setting {
            NotificationSetting::Enabled => "включён",
            NotificationSetting::Disabled => "выключен",
            NotificationSetting::NotSupported => "недоступен",
            NotificationSetting::NotQueried => "ещё не проверен",
            NotificationSetting::Unknown => "неизвестен",
        };
        let alert_style = match status.alert_style {
            NotificationAlertStyle::Alert => "Стиль: предупреждения — остаются до закрытия.",
            NotificationAlertStyle::Banner => "Стиль: баннеры — закрываются автоматически.",
            NotificationAlertStyle::None => "Стиль: без всплывающих уведомлений.",
            NotificationAlertStyle::NotQueried => "Стиль уведомлений ещё не проверен.",
            NotificationAlertStyle::Unknown => {
                "Стиль уведомлений неизвестен. Обновите статус позже."
            }
        };
        let foreground = if status.foreground_delegate_ready {
            "Показ при открытом приложении настроен."
        } else {
            "Показ при открытом приложении недоступен."
        };

        [
            authorization.to_owned(),
            format!(
                "Показ уведомлений: {} · звук: {}.",
                setting_label(status.alert_setting),
                setting_label(status.sound_setting),
            ),
            alert_style.to_owned(),
            format!(
                "Ожидают доставки: {} · в Центре уведомлений: {}.",
                status.pending_count, status.delivered_count,
            ),
            foreground.to_owned(),
        ]
    }

    fn show_toolbar(
        &mut self,
        root_ui: &mut egui::Ui,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) {
        egui::Panel::top("product-toolbar")
            .frame(
                egui::Frame::new()
                    .fill(self.palette.surface)
                    .inner_margin(egui::Margin::symmetric(12, 4)),
            )
            .show(root_ui, |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 36.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        if !self.sidebar_visible {
                            // This row shares the macOS titlebar with its window buttons.
                            ui.add_space(76.0);
                            if sidebar_toggle(ui, self.palette) {
                                self.sidebar_visible = true;
                            }
                        }
                        let (title, hint) = match self.workspace {
                            ProductWorkspace::Calendar => ("Календарь", "Поиск событий"),
                            ProductWorkspace::Tasks => ("Задачи", "Поиск задач"),
                        };
                        let heading = ui.add(
                            egui::Label::new(
                                ui_text(TextRole::Title, title)
                                    .size(18.0)
                                    .color(self.palette.text_primary),
                            )
                            .selectable(false)
                            .sense(egui::Sense::drag()),
                        );
                        drag_window_from(&heading);
                        if !self.sidebar_visible && (self.account_preview || self.demo_mode) {
                            ui.add(
                                egui::Label::new(
                                    ui_text(
                                        TextRole::Meta,
                                        if self.account_preview {
                                            "Только чтение"
                                        } else {
                                            "Пример данных"
                                        },
                                    )
                                    .color(self.palette.text_secondary),
                                )
                                .selectable(false),
                            );
                        }
                        let search_width = (ui.available_width() - 92.0).clamp(124.0, 204.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            toolbar_capsule(self.palette, 21, egui::Margin::symmetric(4, 2)).show(
                                ui,
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 2.0;
                                    if toolbar_icon_button(ui, Icon::Settings, "Настройки", true)
                                        .clicked()
                                    {
                                        intents.push(ProductIntent::OpenSettings);
                                    }
                                    self.show_toolbar_refresh(ui, environment, status, intents);
                                    let query = match self.workspace {
                                        ProductWorkspace::Calendar => &mut self.calendar_search,
                                        ProductWorkspace::Tasks => &mut self.task_search,
                                    };
                                    let (search, cleared) = toolbar_search_field(
                                        ui,
                                        search_width,
                                        query,
                                        hint,
                                        self.palette,
                                    );
                                    if self.search_focus_requested {
                                        search.request_focus();
                                        self.search_focus_requested = false;
                                    }
                                    if search.changed() || cleared {
                                        intents.push(match self.workspace {
                                            ProductWorkspace::Calendar => {
                                                ProductIntent::SetCalendarSearch(query.clone())
                                            }
                                            ProductWorkspace::Tasks => {
                                                ProductIntent::SetTaskSearch(query.clone())
                                            }
                                        });
                                    }
                                },
                            );
                            let drag = ui.allocate_response(
                                egui::vec2(ui.available_width(), 32.0),
                                egui::Sense::drag(),
                            );
                            drag_window_from(&drag);
                        });
                    },
                );
            });
    }

    fn show_toolbar_refresh(
        &self,
        ui: &mut egui::Ui,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) {
        if status == WorkspaceUiStatus::Loading {
            crate::ui_controls::busy_spinner(
                ui,
                self.palette,
                30.0,
                "Синхронизация календарей и задач",
            )
            .on_hover_text("Синхронизация…");
            return;
        }
        let label = if self.toolbar_refresh_blocked {
            "Обновление недоступно, пока завершается операция"
        } else {
            "Обновить календари и задачи"
        };
        if toolbar_icon_button(
            ui,
            Icon::Refresh,
            label,
            environment.external_services_enabled
                && !self.toolbar_refresh_blocked
                && !matches!(
                    status,
                    WorkspaceUiStatus::SetupRequired | WorkspaceUiStatus::SigningIn
                ),
        )
        .clicked()
        {
            intents.push(ProductIntent::Refresh);
        }
    }

    fn show_sidebar(
        &mut self,
        root_ui: &mut egui::Ui,
        snapshot: &WorkspaceSnapshot,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) {
        if !self.sidebar_visible {
            return;
        }
        egui::Panel::left("product-sidebar")
            .default_size(232.0)
            .min_size(220.0)
            .max_size(260.0)
            .show_separator_line(true)
            .frame(
                egui::Frame::new()
                    .fill(self.palette.canvas)
                    .inner_margin(egui::Margin {
                        left: 8,
                        right: 8,
                        top: 4,
                        bottom: 5,
                    }),
            )
            .show(root_ui, |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 32.0),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if sidebar_toggle(ui, self.palette) {
                            self.sidebar_visible = false;
                        }
                        let drag = ui.allocate_response(
                            egui::vec2((ui.available_width() - 80.0).max(0.0), 30.0),
                            egui::Sense::drag(),
                        );
                        drag_window_from(&drag);
                    },
                );
                ui.add_space(5.0);
                ui.spacing_mut().item_spacing.y = 2.0;
                for (workspace, symbol, label) in [
                    (ProductWorkspace::Calendar, Icon::Calendar, "Календарь"),
                    (ProductWorkspace::Tasks, Icon::Tasks, "Задачи"),
                ] {
                    let picked = self.workspace == workspace;
                    let icon_color = if picked {
                        self.palette.accent
                    } else {
                        self.palette.text_secondary
                    };
                    if sidebar_row(ui, self.palette, label, picked, (symbol, icon_color), false) {
                        self.workspace = workspace;
                        intents.push(ProductIntent::SelectWorkspace(workspace));
                    }
                }
                ui.add_space(12.0);
                ui.separator();

                let (heading, action, enabled) = match self.workspace {
                    ProductWorkspace::Calendar => (
                        "Календари",
                        "Новый календарь",
                        !self.demo_mode
                            && !self.account_preview
                            && status == WorkspaceUiStatus::Ready,
                    ),
                    ProductWorkspace::Tasks => (
                        "Списки задач",
                        "Новый список",
                        status == WorkspaceUiStatus::Ready,
                    ),
                };
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 34.0),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if icon_button(ui, Icon::Plus, action, enabled).clicked() {
                            match self.workspace {
                                ProductWorkspace::Calendar => self.calendar_creator.open(),
                                ProductWorkspace::Tasks => self.create_task_list(),
                            }
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add_space(10.0);
                            ui.add(
                                egui::Label::new(
                                    ui_text(TextRole::Meta, heading)
                                        .strong()
                                        .color(self.palette.text_secondary),
                                )
                                .selectable(false),
                            );
                        });
                    },
                );

                let sources_height =
                    (ui.available_height() - SIDEBAR_ACCOUNT_ROW_HEIGHT - 3.0).max(0.0);
                egui::ScrollArea::vertical()
                    .id_salt(("sidebar-sources", self.workspace == ProductWorkspace::Tasks))
                    .max_height(sources_height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.workspace {
                        ProductWorkspace::Calendar => {
                            self.show_calendar_sources(ui, snapshot, intents);
                        }
                        ProductWorkspace::Tasks => {
                            if sidebar_row(
                                ui,
                                self.palette,
                                "Все доски",
                                self.selected_task_list_id.is_none(),
                                (Icon::Board, self.palette.accent),
                                true,
                            ) {
                                self.selected_task_list_id = None;
                                intents.push(ProductIntent::SelectTaskList(None));
                            }
                            let editable = status == WorkspaceUiStatus::Ready
                                && !self.demo_mode
                                && !self.account_preview;
                            for list in self.task_preferences.ordered_boards(&snapshot.task_lists) {
                                let selected =
                                    self.selected_task_list_id.as_deref() == Some(&list.id);
                                let action = ui
                                    .push_id(&list.id, |ui| {
                                        sidebar_row_with_actions(
                                            ui,
                                            self.palette,
                                            &list.title,
                                            selected,
                                            (Icon::Board, board_source_color(&list.id)),
                                            true,
                                            editable,
                                        )
                                    })
                                    .inner;
                                match action {
                                    Some(SidebarRowAction::Select) => {
                                        self.selected_task_list_id = Some(list.id.clone());
                                        intents.push(ProductIntent::SelectTaskList(Some(
                                            list.id.clone(),
                                        )));
                                    }
                                    Some(
                                        action @ (SidebarRowAction::Rename
                                        | SidebarRowAction::Delete),
                                    ) => {
                                        self.edit_task_list(list);
                                        if action == SidebarRowAction::Delete
                                            && let Some(editor) = &mut self.task_list_editor
                                        {
                                            editor.delete_confirmation = true;
                                        }
                                    }
                                    None => {}
                                }
                            }
                        }
                    });

                let (name, label, detail) = if self.account_preview {
                    (
                        "Аккаунт Google",
                        "Только чтение",
                        "Календари и задачи открыты без записи в Google.",
                    )
                } else if self.demo_mode {
                    (
                        "Демо-пространство",
                        "Пример данных",
                        "Google не подключён; изменения не сохраняются.",
                    )
                } else {
                    (
                        "Аккаунт Google",
                        status_label(status),
                        "Текущее состояние подключения",
                    )
                };
                if sidebar_account_footer(
                    ui,
                    self.palette,
                    name,
                    label,
                    detail,
                    status == WorkspaceUiStatus::Ready,
                    if self.demo_mode || self.account_preview {
                        None
                    } else {
                        self.google_account_avatar.0.as_ref()
                    },
                ) {
                    intents.push(ProductIntent::OpenSettings);
                }
            });
    }

    fn show_calendar_sources(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &WorkspaceSnapshot,
        intents: &mut Vec<ProductIntent>,
    ) {
        let all_ids: HashSet<_> = snapshot
            .calendars
            .iter()
            .map(|calendar| calendar.id.clone())
            .collect();
        if let Some(selected) = self.visible_calendar_ids.as_mut() {
            selected.extend(all_ids.difference(&self.known_calendar_ids).cloned());
        }
        self.known_calendar_ids = all_ids.clone();
        if self
            .selected_calendar_id
            .as_ref()
            .is_none_or(|id| !all_ids.contains(id))
        {
            self.selected_calendar_id = snapshot
                .calendars
                .iter()
                .find(|calendar| calendar.is_writable())
                .or_else(|| snapshot.calendars.first())
                .map(|calendar| calendar.id.clone());
        }
        for calendar in &snapshot.calendars {
            let selected = self.selected_calendar_id.as_deref() == Some(calendar.id.as_str());
            let visible = self
                .visible_calendar_ids
                .as_ref()
                .is_none_or(|selected| selected.contains(&calendar.id));
            let toggled = ui
                .push_id(&calendar.id, |ui| {
                    calendar_source_row(ui, self.palette, calendar, selected, visible)
                })
                .inner;
            if toggled {
                self.selected_calendar_id = Some(calendar.id.clone());
                let visible = !visible;
                let selected = self
                    .visible_calendar_ids
                    .get_or_insert_with(|| all_ids.clone());
                if visible {
                    selected.insert(calendar.id.clone());
                } else {
                    selected.remove(&calendar.id);
                }
                self.known_calendar_ids = all_ids.clone();
                intents.push(ProductIntent::ToggleCalendarVisibility {
                    calendar_id: calendar.id.clone(),
                    visible,
                });
            }
        }
        if snapshot.calendars.is_empty() {
            ui.label(
                RichText::new("Календари не загружены")
                    .small()
                    .color(self.palette.text_secondary),
            );
        }
    }

    fn show_calendar(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &WorkspaceSnapshot,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) {
        use crate::ui_icons::{Icon, icon_button};
        use crate::ui_typography::{TextRole, text};

        // A calendar canvas is not a text document. Static headings and
        // placeholders should never claim the I-beam over the painted grid.
        // TextEdit still supplies its own cursor in the search bar and editors.
        ui.style_mut().interaction.selectable_labels = false;
        let active = self.calendar_cursor(environment);
        let caption = if self.calendar_mode == CalendarPresentationMode::Month {
            month_caption(local_date(active, environment.time_zone))
        } else {
            CalendarDatePolicy::range_containing(
                active,
                self.calendar_mode,
                environment.time_zone,
                environment.first_weekday,
            )
            .as_ref()
            .map_or_else(
                || "Календарь".to_owned(),
                |range| calendar_period_title(range, self.calendar_mode, environment.now),
            )
        };

        let caption_width = ui
            .painter()
            .layout_no_wrap(
                caption.clone(),
                ui_font(TextRole::Title),
                self.palette.text_primary,
            )
            .size()
            .x;
        // Reserve room for both button groups. Use two rows for unusually long
        // captions rather than clipping the create action in a small window.
        let wide_toolbar = ui.available_width() >= caption_width + 425.0;
        ui.horizontal(|ui| {
            if icon_button(ui, Icon::ChevronLeft, "Предыдущий период", true).clicked()
                && self.navigate_calendar(-1, environment)
            {
                intents.push(ProductIntent::NavigateCalendar { amount: -1 });
            }
            if ui
                .add(
                    egui::Button::new(
                        text(TextRole::Emphasis, "Сегодня").color(self.palette.text_primary),
                    )
                    .fill(self.palette.surface)
                    .stroke(egui::Stroke::new(1.0, self.palette.divider))
                    .corner_radius(10)
                    .min_size(egui::vec2(74.0, 30.0)),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                self.go_to_today(environment);
                intents.push(ProductIntent::GoToToday);
            }
            if icon_button(ui, Icon::ChevronRight, "Следующий период", true).clicked()
                && self.navigate_calendar(1, environment)
            {
                intents.push(ProductIntent::NavigateCalendar { amount: 1 });
            }
            ui.add_space(5.0);
            ui.add(
                egui::Label::new(text(TextRole::Title, &caption).color(self.palette.text_primary))
                    .truncate(),
            );
            if wide_toolbar {
                self.show_calendar_mode_controls(ui, snapshot, environment, status, intents);
            }
        });
        if !wide_toolbar {
            ui.add_space(5.0);
            // A right-to-left scope directly in the central panel inherits
            // its full vertical extent. Give it a real toolbar row first.
            ui.horizontal(|ui| {
                self.show_calendar_mode_controls(ui, snapshot, environment, status, intents);
            });
        }
        ui.add_space(6.0);

        let range = CalendarDatePolicy::range_containing(
            self.calendar_cursor(environment),
            self.calendar_mode,
            environment.time_zone,
            environment.first_weekday,
        );

        if status == WorkspaceUiStatus::Loading {
            ui.horizontal(|ui| {
                crate::ui_controls::busy_spinner(ui, self.palette, 16.0, "Загрузка календаря");
                ui.label("Загружаем данные…");
            });
        }
        self.show_sync_banner(ui, status);

        let Some(range) = range else {
            ui.label(
                RichText::new("Не удалось определить диапазон календаря.")
                    .color(self.palette.text_secondary),
            );
            return;
        };

        let visible_ids = self.visible_calendar_ids.as_ref();
        let selected_list = self.selected_task_list_id.as_deref();
        let projection = CalendarWorkspaceProjection::new(
            &range,
            self.calendar_mode == CalendarPresentationMode::Day,
            &calendar_events_for_range(snapshot, &range, visible_ids),
            &snapshot.tasks,
            visible_ids,
            selected_list,
            &self.calendar_search,
        );
        let Some(projection) = projection else {
            ui.label(
                RichText::new("Не удалось построить календарный диапазон.")
                    .color(self.palette.text_secondary),
            );
            return;
        };

        let range_covered = calendar_range_is_covered(snapshot, &range, visible_ids);
        let content_state =
            projection.content_state(range_covered, !self.calendar_search.is_empty());

        if content_state != CalendarContentState::HasContent {
            ui.add_space(8.0);
            ui.label(
                RichText::new(calendar_content_label(content_state))
                    .color(self.palette.text_secondary),
            );
        }
        if !projection.undated_tasks.is_empty() {
            let id = ui.make_persistent_id("calendar-undated-tasks");
            let mut collapse = egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                id,
                false,
            );
            let header = calendar_undated_header(
                ui,
                self.palette,
                projection.undated_tasks.len(),
                collapse.is_open(),
                id,
            );
            if header.clicked() {
                collapse.toggle(ui);
            }
            collapse.show_body_unindented(ui, |ui| {
                let task_environment = ProductUiEnvironment {
                    external_services_enabled: environment.external_services_enabled
                        && status == WorkspaceUiStatus::Ready,
                    ..environment
                };
                egui::ScrollArea::vertical()
                    .id_salt("calendar-undated-list")
                    .max_height(136.0)
                    .show_rows(ui, 21.0, projection.undated_tasks.len(), |ui, rows| {
                        for task in &projection.undated_tasks[rows] {
                            calendar_date_task(
                                ui,
                                task,
                                self.is_task_favorite(&task.id),
                                task_environment,
                                intents,
                            );
                        }
                    });
            });
            // The weekday labels already have an inset inside the grid header.
            // Compensate for it so the gaps around the task strip look even.
            ui.add_space(4.0);
        }

        let slot = match self.calendar_mode {
            CalendarPresentationMode::Month => self.show_month(
                ui,
                environment,
                &projection,
                &snapshot.calendars,
                environment.external_services_enabled && status == WorkspaceUiStatus::Ready,
                intents,
            ),
            CalendarPresentationMode::Day | CalendarPresentationMode::Week => self
                .show_day_or_week(
                    ui,
                    ProductUiEnvironment {
                        external_services_enabled: environment.external_services_enabled
                            && status == WorkspaceUiStatus::Ready,
                        ..environment
                    },
                    &projection,
                    &snapshot.calendars,
                    intents,
                ),
        };
        if slot.is_some() {
            self.create_event_from_slot(snapshot, environment, slot);
        }
    }

    fn show_calendar_mode_controls(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &WorkspaceSnapshot,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let unavailable = event_create_unavailable(
                status,
                environment.external_services_enabled,
                snapshot.calendars.iter().any(CalendarInfo::is_writable),
            );
            let can_create = unavailable.is_none();
            let create = styled_icon_text_button(
                ui,
                self.palette,
                Icon::Plus,
                "Событие",
                IconTextButtonStyle::PrimaryAction,
                can_create,
            );
            create.widget_info(|| {
                let label = unavailable.map_or_else(
                    || "Создать событие".to_owned(),
                    |reason| format!("Создать событие: {reason}"),
                );
                egui::WidgetInfo::labeled(egui::Role::Button, can_create, label)
            });
            if create.clicked() {
                self.create_workspace_item(snapshot, environment, status);
            }
            ui.add_space(5.0);
            if let Some(mode) = crate::ui_controls::sliding_segments(
                ui,
                "calendar-view-mode",
                self.palette,
                &[
                    (CalendarPresentationMode::Day, "День"),
                    (CalendarPresentationMode::Week, "Неделя"),
                    (CalendarPresentationMode::Month, "Месяц"),
                ],
                self.calendar_mode,
            ) {
                self.calendar_mode = mode;
                intents.push(ProductIntent::SetCalendarMode(mode));
            }
        });
    }

    fn show_day_or_week(
        &self,
        ui: &mut egui::Ui,
        environment: ProductUiEnvironment,
        projection: &CalendarWorkspaceProjection,
        calendars: &[CalendarInfo],
        intents: &mut Vec<ProductIntent>,
    ) -> Option<CalendarDraftSlot> {
        use crate::ui_typography::{TextRole, font, text};

        let is_day = self.calendar_mode == CalendarPresentationMode::Day;
        const AXIS: f32 = 59.0;
        let day_count = projection.days.len().max(1);
        let minimum_column = if is_day { 220.0 } else { 86.0 };
        let column_width = ((ui.available_width() - AXIS) / day_count as f32).max(minimum_column);
        let document_width = AXIS + column_width * day_count as f32;
        let header_height = 62.0;
        let date_only_items = projection
            .days
            .iter()
            .map(|day| day.all_day_event_count + day.tasks.len())
            .max()
            .unwrap_or_default();
        let date_only_height = if date_only_items == 0 {
            0.0
        } else {
            (17.0 + 22.0 * date_only_items as f32).min(83.0)
        };
        let available_height = ui.available_height();
        let today = local_date(environment.now, environment.time_zone);
        let guide = color_over(self.palette.divider, self.palette.surface, 0.68);
        let intervals: Vec<_> = projection
            .days
            .iter()
            .map(|day| CalendarTimeGridLayout::day_interval(day.date, environment.time_zone))
            .collect();
        let hours: Vec<_> = intervals
            .iter()
            .map(|interval| {
                interval.as_ref().map_or_else(Vec::new, |interval| {
                    CalendarTimeGridLayout::hour_marks(interval, environment.time_zone)
                })
            })
            .collect();
        let axis_hours = hours.iter().find(|marks| !marks.is_empty());
        let max_minutes = intervals
            .iter()
            .flatten()
            .map(|interval| (interval.end_exclusive - interval.start).num_minutes())
            .max()
            .unwrap_or(1440) as f32;
        let points_per_minute = CalendarGridLayout::POINTS_PER_MINUTE as f32;
        let typography = CalendarTimedCardLayout::default();
        let bottom_padding = CalendarTimedCardLayout::bottom_padding(typography.minimum_height);
        let document_height = max_minutes * points_per_minute + bottom_padding as f32;
        let initial_hour = axis_hours
            .and_then(|marks| marks.iter().find(|mark| mark.local_hour == 8))
            .map_or(480.0, |mark| mark.offset_minutes) as f32;
        let calendar_by_id: HashMap<_, _> = calendars
            .iter()
            .map(|calendar| (calendar.id.as_str(), calendar))
            .collect();
        let can_create = environment.external_services_enabled
            && self.event_editor.is_none()
            && calendars.iter().any(CalendarInfo::is_writable);
        let mut selected_slot = None;
        let mut drag = CalendarGridDrag::load(
            ui,
            self.calendar_mode,
            projection,
            can_create && !self.toolbar_refresh_blocked,
        );
        egui::ScrollArea::horizontal()
            .id_salt("calendar-time-grid-horizontal")
            .auto_shrink(false)
            .show_viewport(ui, |ui, horizontal_viewport| {
                ui.set_min_width(document_width);
                let header_origin = ui
                    .allocate_exact_size(
                        egui::vec2(document_width, header_height + date_only_height + 1.0),
                        egui::Sense::hover(),
                    )
                    .0
                    .min;
                let axis_left = header_origin.x + horizontal_viewport.min.x;
                let columns_clip = ui.clip_rect().intersect(egui::Rect::from_min_max(
                    egui::pos2(axis_left + AXIS, ui.clip_rect().top()),
                    ui.clip_rect().max,
                ));
                let header_painter = ui.painter().with_clip_rect(columns_clip);
                for (column, day) in projection.days.iter().enumerate() {
                    let left = header_origin.x + AXIS + column as f32 * column_width;
                    let header = egui::Rect::from_min_size(
                        egui::pos2(left, header_origin.y),
                        egui::vec2(column_width, header_height),
                    );
                    if !header.intersects(columns_clip) {
                        continue;
                    }
                    let is_today = day.date == today;
                    header_painter.rect_filled(header, 0.0, self.palette.surface);
                    let caption = day_heading(day.date);
                    let weekday = caption
                        .split_once(' ')
                        .map_or(caption.as_str(), |(day, _)| day);
                    let heading = ui.interact(
                        header.intersect(columns_clip),
                        ui.make_persistent_id(("calendar-time-heading", day.date)),
                        egui::Sense::hover(),
                    );
                    heading.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::Label,
                            true,
                            format!(
                                "{}{weekday}, {}",
                                if is_today { "Сегодня, " } else { "" },
                                day.date
                            ),
                        )
                    });
                    header_painter.text(
                        egui::pos2(header.center().x, header.top() + 7.0),
                        egui::Align2::CENTER_TOP,
                        weekday,
                        font(TextRole::Tiny),
                        if is_today {
                            self.palette.accent
                        } else {
                            self.palette.text_secondary
                        },
                    );
                    let numeral = egui::pos2(header.center().x, header.top() + 39.0);
                    if is_today {
                        header_painter.circle_filled(numeral, 16.0, self.palette.accent);
                    }
                    header_painter.text(
                        numeral,
                        egui::Align2::CENTER_CENTER,
                        day.date.day().to_string(),
                        font(TextRole::Title),
                        if is_today {
                            calendar_solid_ink(self.palette.accent)
                        } else {
                            self.palette.text_primary
                        },
                    );
                    if date_only_height > 0.0 {
                        let date_only = egui::Rect::from_min_size(
                            egui::pos2(left, header_origin.y + header_height),
                            egui::vec2(column_width, date_only_height),
                        );
                        header_painter.rect_filled(
                            date_only,
                            0.0,
                            color_over(self.palette.canvas, self.palette.surface, 0.64),
                        );
                        header_painter.vline(
                            date_only.left(),
                            date_only.y_range(),
                            egui::Stroke::new(1.0, guide),
                        );
                        let inner = date_only.shrink2(egui::vec2(6.0, 3.0));
                        drag.offer(
                            CalendarDropArea::Date {
                                date: day.date,
                                timed: false,
                            },
                            date_only,
                            columns_clip,
                        );
                        let mut header_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .id_salt(("calendar-date-only", day.date))
                                .max_rect(inner)
                                .layout(egui::Layout::top_down(egui::Align::Min)),
                        );
                        header_ui.set_clip_rect(columns_clip.intersect(inner));
                        header_ui.spacing_mut().item_spacing.y = 2.0;
                        egui::ScrollArea::vertical()
                            .id_salt("calendar-date-only-scroll")
                            .max_height(inner.height())
                            .min_scrolled_height(0.0)
                            .show(&mut header_ui, |ui| {
                                if day.all_day_event_count != 0 {
                                    ui.label(
                                        text(TextRole::Tiny, "Весь день")
                                            .color(self.palette.text_secondary),
                                    );
                                }
                                for event in day.events.iter().filter(|event| event.is_all_day()) {
                                    let calendar =
                                        calendar_by_id.get(event.calendar_id.as_str()).copied();
                                    let response = calendar_event_chip(
                                        ui,
                                        event,
                                        calendar,
                                        environment,
                                        environment.external_services_enabled,
                                        21.0,
                                    );
                                    drag.begin(&response, event, calendar, day.date, None);
                                    if response.clicked() {
                                        intents.push(ProductIntent::OpenEvent(event.identity()));
                                    }
                                }
                                if !day.tasks.is_empty() {
                                    ui.label(
                                        text(TextRole::Tiny, "Задачи").color(self.palette.task),
                                    );
                                }
                                for task in &day.tasks {
                                    calendar_date_task(
                                        ui,
                                        task,
                                        self.is_task_favorite(&task.id),
                                        environment,
                                        intents,
                                    );
                                }
                            });
                    }
                }
                let offset = projection
                    .days
                    .first()
                    .map_or_else(|| environment.now, |day| day.day_start)
                    .with_timezone(&environment.time_zone)
                    .format("%:z")
                    .to_string();
                let zone = format!("UTC{}", offset.strip_suffix(":00").unwrap_or(&offset));
                ui.painter().text(
                    egui::pos2(
                        axis_left + AXIS - 7.0,
                        header_origin.y + header_height - 13.0,
                    ),
                    egui::Align2::RIGHT_CENTER,
                    zone,
                    font(TextRole::Tiny),
                    self.palette.text_secondary,
                );
                let header_end = header_origin.y + header_height + date_only_height + 1.0;
                ui.painter().hline(
                    axis_left..=columns_clip.right(),
                    header_end,
                    egui::Stroke::new(1.0, self.palette.divider),
                );

                let vertical_salt = ("calendar-time-grid-vertical", is_day);
                let mut vertical = egui::ScrollArea::vertical()
                    .id_salt(vertical_salt)
                    .auto_shrink(false)
                    .min_scrolled_height(0.0)
                    .max_height(
                        (available_height - header_height - date_only_height - 18.0).max(0.0),
                    );
                // ScrollArea wraps its salt before forming the persistent ID.
                // Looking up the raw tuple misses its state and resets 08:00 every frame.
                let vertical_id = ui.make_persistent_id(egui::IdSalt::new(vertical_salt));
                if egui::scroll_area::State::load(ui.ctx(), vertical_id).is_none() {
                    vertical = vertical.vertical_scroll_offset(initial_hour * points_per_minute);
                }
                vertical.show(ui, |ui| {
                    let grid = ui
                        .allocate_exact_size(
                            egui::vec2(document_width, document_height),
                            egui::Sense::hover(),
                        )
                        .0;
                    let clip = columns_clip.intersect(ui.clip_rect());
                    let painter = ui.painter().with_clip_rect(clip);
                    for (column, day) in projection.days.iter().enumerate() {
                        let Some(interval) = &intervals[column] else {
                            continue;
                        };
                        let day_height = (interval.end_exclusive - interval.start)
                            .num_milliseconds() as f32
                            / 60_000.0
                            * points_per_minute;
                        let column_rect = egui::Rect::from_min_size(
                            egui::pos2(
                                grid.left() + AXIS + column as f32 * column_width,
                                grid.top(),
                            ),
                            egui::vec2(column_width, day_height),
                        );
                        if !column_rect.intersects(clip) {
                            continue;
                        }
                        drag.offer(
                            CalendarDropArea::Timed {
                                start: interval.start,
                                end: interval.end_exclusive,
                            },
                            column_rect,
                            clip,
                        );
                        let mut empty_click = can_create
                            .then(|| {
                                let response = ui
                                    .interact(
                                        column_rect.intersect(clip),
                                        ui.make_persistent_id(("calendar-time-slot", day.date)),
                                        egui::Sense::CLICK,
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                                calendar_stationary_click(&response, column_rect.min)
                            })
                            .flatten();
                        painter.rect_filled(
                            column_rect,
                            0.0,
                            if day.date.as_naive_date().weekday().num_days_from_monday() >= 5 {
                                color_over(self.palette.canvas, self.palette.surface, 0.38)
                            } else {
                                self.palette.surface
                            },
                        );
                        painter.vline(
                            column_rect.left(),
                            column_rect.y_range(),
                            egui::Stroke::new(1.0, guide),
                        );
                        let day_marks = &hours[column];
                        let different_hours = axis_hours.is_some_and(|axis| axis != day_marks);
                        for mark in day_marks {
                            let y = grid.top() + mark.offset_minutes as f32 * points_per_minute;
                            if y < clip.top() || y > clip.bottom() {
                                continue;
                            }
                            painter.hline(column_rect.x_range(), y, egui::Stroke::new(1.0, guide));
                            if different_hours {
                                painter.text(
                                    egui::pos2(column_rect.right() - 3.0, y + 2.0),
                                    egui::Align2::RIGHT_TOP,
                                    &mark.label,
                                    font(TextRole::Tiny),
                                    self.palette.text_secondary,
                                );
                            }
                        }
                        let events: HashMap<_, _> = day
                            .events
                            .iter()
                            .filter(|event| !event.is_all_day())
                            .map(|event| (event.identity(), event))
                            .collect();
                        for placement in
                            day.timed_placements(environment.time_zone, typography.minimum_height)
                        {
                            let card = timed_event_card_rect(
                                column_rect,
                                &placement,
                                typography.minimum_height,
                            );
                            let Some(event) = events
                                .get(&placement.identity)
                                .filter(|_| card.intersects(clip))
                            else {
                                continue;
                            };
                            if empty_click
                                .is_some_and(|position| card.intersect(clip).contains(position))
                            {
                                empty_click = None;
                            }
                            let calendar = calendar_by_id.get(event.calendar_id.as_str()).copied();
                            let can_resize = can_create && !self.toolbar_refresh_blocked;
                            let can_resize_start = can_resize
                                && event.start.instant.is_some_and(|start| {
                                    start >= interval.start && start < interval.end_exclusive
                                });
                            let can_resize_end = can_resize
                                && event.end.instant.is_some_and(|end| {
                                    end > interval.start && end <= interval.end_exclusive
                                });
                            let (response, resize_start, resize_end) = show_timed_event_card(
                                ui,
                                (card, clip),
                                event,
                                calendar,
                                environment,
                                (day.date, &placement.identity),
                                (can_resize_start, can_resize_end),
                                intents,
                            );
                            if let Some(resize) = resize_start {
                                drag.begin_resize(
                                    &resize,
                                    event,
                                    calendar,
                                    day.date,
                                    CalendarResizeEdge::Start,
                                );
                            }
                            if let Some(resize) = resize_end {
                                drag.begin_resize(
                                    &resize,
                                    event,
                                    calendar,
                                    day.date,
                                    CalendarResizeEdge::End,
                                );
                            }
                            drag.begin(
                                &response,
                                event,
                                calendar,
                                day.date,
                                Some((interval, column_rect.top())),
                            );
                        }
                        if let Some(position) = empty_click {
                            selected_slot = timed_calendar_draft_slot(
                                position.y - column_rect.top(),
                                interval,
                                environment.time_zone,
                            );
                        }
                    }
                    let axis_rect = egui::Rect::from_min_size(
                        egui::pos2(axis_left, grid.top()),
                        egui::vec2(AXIS, document_height),
                    );
                    let axis_painter = ui.painter().with_clip_rect(axis_rect);
                    axis_painter.rect_filled(axis_rect, 0.0, self.palette.surface);
                    if let Some(axis_hours) = axis_hours {
                        for mark in axis_hours {
                            let y = grid.top() + mark.offset_minutes as f32 * points_per_minute;
                            if y < ui.clip_rect().top() - 0.5 || y + 13.0 > ui.clip_rect().bottom()
                            {
                                continue;
                            }
                            axis_painter.text(
                                egui::pos2(axis_rect.right() - 9.0, y + 1.0),
                                egui::Align2::RIGHT_TOP,
                                &mark.label,
                                font(TextRole::Tiny),
                                self.palette.text_secondary,
                            );
                            axis_painter.hline(
                                (axis_rect.right() - 5.0)..=axis_rect.right(),
                                y,
                                egui::Stroke::new(1.0, guide),
                            );
                        }
                    }
                });
            });
        if drag.finish(ui, environment, projection, calendars, intents) {
            return None;
        }
        selected_slot
    }

    fn show_month(
        &mut self,
        ui: &mut egui::Ui,
        environment: ProductUiEnvironment,
        projection: &CalendarWorkspaceProjection,
        calendars: &[CalendarInfo],
        can_edit: bool,
        intents: &mut Vec<ProductIntent>,
    ) -> Option<CalendarDraftSlot> {
        use crate::ui_typography::{TextRole, font};

        const GAP: f32 = 6.0;
        const HEADER_HEIGHT: f32 = 29.0;
        let first = projection.days.first()?.date;
        let active = local_date(self.calendar_cursor(environment), environment.time_zone);
        let today = local_date(environment.now, environment.time_zone);
        let weeks = projection.days.last().map_or(1, |day| {
            month_grid_slot(first, day.date, environment.first_weekday) / 7 + 1
        });
        let total_gaps = GAP * weeks.saturating_sub(1) as f32;
        let row_height = ((ui.available_height() - HEADER_HEIGHT - total_gaps) / weeks as f32)
            .clamp(MONTH_MIN_ROW_HEIGHT, 130.0);
        let document_height = HEADER_HEIGHT + row_height * weeks as f32 + total_gaps;
        let calendar_by_id: HashMap<_, _> = calendars
            .iter()
            .map(|calendar| (calendar.id.as_str(), calendar))
            .collect();
        let mut open_day = None;
        let can_create = can_edit
            && self.event_editor.is_none()
            && calendars.iter().any(CalendarInfo::is_writable);
        let mut selected_slot = None;
        let mut drag = CalendarGridDrag::load(
            ui,
            self.calendar_mode,
            projection,
            can_create && !self.toolbar_refresh_blocked,
        );
        egui::ScrollArea::both()
            .id_salt(("calendar-month-scroll", active.year(), active.month()))
            .auto_shrink(false)
            .show(ui, |ui| {
                // Fit after accounting for the scroll viewport, including its
                // vertical scrollbar. Use horizontal scroll only below 400 pt.
                let document_width = ui.available_width().max(400.0);
                let column_width = (document_width - GAP * 6.0) / 7.0;
                let document = ui
                    .allocate_exact_size(
                        egui::vec2(document_width, document_height),
                        egui::Sense::hover(),
                    )
                    .0;
                let clip = ui.clip_rect();
                for (column, weekday) in weekday_headers(environment.first_weekday)
                    .iter()
                    .enumerate()
                {
                    let center_x =
                        document.left() + column as f32 * (column_width + GAP) + column_width / 2.0;
                    ui.painter().text(
                        egui::pos2(center_x, document.top() + HEADER_HEIGHT / 2.0),
                        egui::Align2::CENTER_CENTER,
                        weekday,
                        font(TextRole::Tiny),
                        self.palette.text_secondary,
                    );
                }
                for day in &projection.days {
                    let slot = month_grid_slot(first, day.date, environment.first_weekday);
                    let bounds = egui::Rect::from_min_size(
                        document.min
                            + egui::vec2(
                                (slot % 7) as f32 * (column_width + GAP),
                                HEADER_HEIGHT + (slot / 7) as f32 * (row_height + GAP),
                            ),
                        egui::vec2(column_width, row_height),
                    );
                    if !bounds.intersects(clip) {
                        continue;
                    }
                    drag.offer(
                        CalendarDropArea::Date {
                            date: day.date,
                            timed: true,
                        },
                        bounds,
                        clip,
                    );
                    let in_month =
                        (active.year(), active.month()) == (day.date.year(), day.date.month());
                    let is_today = day.date == today;
                    let base = if in_month {
                        self.palette.surface
                    } else {
                        self.palette.canvas
                    };
                    let fill = if is_today {
                        color_over(self.palette.accent, base, 0.08)
                    } else {
                        base
                    };
                    ui.painter().rect(
                        bounds,
                        8.0,
                        fill,
                        egui::Stroke::new(1.0, self.palette.divider),
                        egui::StrokeKind::Inside,
                    );
                    let inner = bounds.shrink(5.0);
                    let mut cell = ui.new_child(
                        egui::UiBuilder::new()
                            .id_salt(("calendar-month-day", day.date))
                            .max_rect(inner)
                            .layout(egui::Layout::top_down_justified(egui::Align::Min)),
                    );
                    cell.set_clip_rect(clip.intersect(inner));
                    cell.spacing_mut().item_spacing.y = 2.0;
                    if month_date_button(&mut cell, day.date, in_month, is_today, self.palette)
                        .clicked()
                    {
                        open_day = Some(day.day_start);
                    }

                    let mut events: Vec<_> = day.events.iter().collect();
                    events.sort_by(|left, right| {
                        right
                            .is_all_day()
                            .cmp(&left.is_all_day())
                            .then(left.start.instant.cmp(&right.start.instant))
                            .then_with(|| left.calendar_id.cmp(&right.calendar_id))
                            .then_with(|| left.id.cmp(&right.id))
                    });
                    let total_entries = events.len() + day.tasks.len();
                    let visible_budget = month_entries_budget(inner.height(), total_entries);
                    let shown_events = events.len().min(visible_budget);
                    let shown_tasks = day.tasks.len().min(visible_budget - shown_events);
                    for event in events.into_iter().take(shown_events) {
                        let calendar = calendar_by_id.get(event.calendar_id.as_str()).copied();
                        let response = calendar_event_chip(
                            &mut cell,
                            event,
                            calendar,
                            environment,
                            can_edit,
                            MONTH_ENTRY_HEIGHT,
                        );
                        drag.begin(&response, event, calendar, day.date, None);
                        if response.clicked() {
                            intents.push(ProductIntent::OpenEvent(event.identity()));
                        }
                    }
                    for task in day.tasks.iter().take(shown_tasks) {
                        if month_task_button(&mut cell, task, self.palette).clicked() {
                            let identity = task.selection_identity();
                            if can_edit {
                                intents.push(ProductIntent::SetTaskCompleted {
                                    identity,
                                    completed: !task.completed,
                                });
                            } else {
                                intents.push(ProductIntent::OpenTask(identity));
                            }
                        }
                    }
                    let hidden = total_entries - shown_events - shown_tasks;
                    if hidden > 0
                        && month_overflow_button(&mut cell, hidden, day.date, self.palette)
                            .clicked()
                    {
                        open_day = Some(day.day_start);
                    }
                    let empty_top = cell.min_rect().bottom();
                    if can_create && empty_top < inner.bottom() - 3.0 {
                        let empty = egui::Rect::from_min_max(
                            egui::pos2(inner.left(), empty_top),
                            inner.max,
                        )
                        .intersect(clip);
                        if empty.is_positive() {
                            let response = cell
                                .interact(
                                    empty,
                                    cell.make_persistent_id("calendar-month-slot"),
                                    egui::Sense::CLICK,
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                            if calendar_stationary_click(&response, bounds.min).is_some() {
                                selected_slot = Some(CalendarDraftSlot::AllDay(day.date));
                            }
                        }
                    }
                }
            });
        if drag.finish(ui, environment, projection, calendars, intents) {
            return None;
        }
        if let Some(day) = open_day {
            self.calendar_cursor = Some(day);
            self.calendar_mode = CalendarPresentationMode::Day;
            intents.push(ProductIntent::SetCalendarMode(
                CalendarPresentationMode::Day,
            ));
            return None;
        }
        selected_slot
    }

    /// Keeps the draft in the UI until the application reports a verified save.
    pub fn task_save_finished(&mut self, saved: bool) {
        if saved {
            self.task_editor = None;
        } else if let Some(editor) = self.task_editor.as_mut() {
            editor.saving = false;
        }
    }

    pub fn task_delete_finished(&mut self, deleted: bool) {
        if deleted
            || self
                .task_editor
                .as_ref()
                .is_some_and(|editor| editor.delete_from_menu)
        {
            self.task_editor = None;
        } else if let Some(editor) = self.task_editor.as_mut() {
            editor.saving = false;
            editor.delete_confirmation = false;
        }
    }

    pub fn completed_task_delete_finished(&mut self) {
        self.completed_delete_in_progress = false;
        self.completed_delete_confirmation = None;
    }

    pub fn task_list_save_finished(&mut self, saved: bool, selected_id: Option<String>) {
        if saved {
            self.task_list_editor = None;
            if selected_id.is_some() {
                self.selected_task_list_id = selected_id;
            }
        } else if let Some(editor) = self.task_list_editor.as_mut() {
            editor.saving = false;
        }
    }

    pub fn task_list_delete_finished(&mut self, deleted: bool) {
        if deleted {
            self.task_list_editor = None;
            self.selected_task_list_id = None;
        } else {
            self.task_list_editor = None;
        }
    }

    pub fn create_task_list(&mut self) {
        self.task_list_editor = Some(TaskListEditorDraft {
            focus_title_on_open: true,
            ..TaskListEditorDraft::default()
        });
    }

    pub fn edit_task_list(&mut self, task_list: &TaskList) {
        self.task_list_editor = Some(TaskListEditorDraft {
            identity: Some(task_list.id.clone()),
            focus_title_on_open: true,
            title: task_list.title.clone(),
            ..TaskListEditorDraft::default()
        });
    }

    pub fn edit_task(&mut self, task: &GoogleTask) {
        self.edit_task_with_reminder(task, None, chrono_tz::UTC);
    }

    pub fn edit_task_with_reminder(
        &mut self,
        task: &GoogleTask,
        reminder_at: Option<DateTime<Utc>>,
        time_zone: Tz,
    ) {
        if task.deleted {
            return;
        }
        self.task_editor = Some(TaskEditorDraft {
            identity: Some(task.selection_identity()),
            task_list_id: Some(task.task_list_id.clone()),
            focus_title_on_open: true,
            title: task.title.clone(),
            notes: task.notes.clone().unwrap_or_default(),
            due: task.due.map_or_else(String::new, |date| date.to_string()),
            local_reminder_enabled: reminder_at.is_some(),
            local_reminder_at: reminder_at.map_or_else(String::new, |date| {
                date.with_timezone(&time_zone)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            }),
            ..TaskEditorDraft::default()
        });
    }

    pub(crate) fn request_task_deletion(&mut self, task: &GoogleTask) {
        if !task.deleted {
            self.task_editor = Some(TaskEditorDraft {
                identity: Some(task.selection_identity()),
                title: task.title.clone(),
                delete_confirmation: true,
                delete_from_menu: true,
                ..TaskEditorDraft::default()
            });
        }
    }

    /// Keeps the event draft open until a mutation passes exact read-back.
    pub fn event_save_finished(&mut self, saved: bool) {
        if saved {
            self.event_editor = None;
        } else if let Some(editor) = self.event_editor.as_mut() {
            editor.saving = false;
        }
    }

    pub fn event_delete_finished(&mut self, deleted: bool) {
        if deleted {
            self.event_editor = None;
        } else if let Some(editor) = self.event_editor.as_mut() {
            editor.saving = false;
            editor.delete_confirmation = false;
        }
    }

    pub fn edit_event(
        &mut self,
        event: &CalendarEvent,
        calendar: &crate::domain::CalendarInfo,
        fallback_time_zone: Tz,
    ) -> bool {
        self.edit_event_with_reminder(event, calendar, fallback_time_zone, None)
    }

    pub fn edit_event_with_reminder(
        &mut self,
        event: &CalendarEvent,
        calendar: &crate::domain::CalendarInfo,
        fallback_time_zone: Tz,
        local_reminder_at: Option<DateTime<Utc>>,
    ) -> bool {
        if event.recurring
            || event.status.as_deref() == Some("cancelled")
            || !calendar.is_writable()
            || event.calendar_id != calendar.id
        {
            return false;
        }
        let fallback_time_zone_id = fallback_time_zone.to_string();
        let time_zone_id = event
            .start
            .time_zone_id
            .as_deref()
            .or(calendar.time_zone_id.as_deref())
            .unwrap_or(&fallback_time_zone_id);
        let Ok(time_zone) = time_zone_id.parse::<Tz>() else {
            return false;
        };
        let (all_day, start, end) = match (event.start.date_only, event.end.date_only) {
            (Some(start), Some(end_exclusive)) => {
                let Some(inclusive_end) = end_exclusive.checked_add_days(-1) else {
                    return false;
                };
                (true, start.to_string(), inclusive_end.to_string())
            }
            (None, None) => {
                let (Some(start), Some(end)) = (event.start.instant, event.end.instant) else {
                    return false;
                };
                (
                    false,
                    start
                        .with_timezone(&time_zone)
                        .format("%Y-%m-%d %H:%M")
                        .to_string(),
                    end.with_timezone(&time_zone)
                        .format("%Y-%m-%d %H:%M")
                        .to_string(),
                )
            }
            _ => return false,
        };
        self.event_editor = Some(EventEditorDraft {
            identity: Some(event.identity()),
            calendar_id: Some(calendar.id.clone()),
            focus_title_on_open: true,
            title: event.title.clone(),
            all_day,
            start,
            end,
            time_zone_id: time_zone_id.to_owned(),
            local_reminder_enabled: local_reminder_at.is_some(),
            local_reminder_at: local_reminder_at.map_or_else(String::new, |date| {
                date.with_timezone(&fallback_time_zone)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            }),
            ..EventEditorDraft::default()
        });
        true
    }

    fn show_task_list_editor(
        &mut self,
        context: &egui::Context,
        snapshot: &WorkspaceSnapshot,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) {
        let Some(editor) = self.task_list_editor.as_mut() else {
            return;
        };
        let identity_exists = editor.identity.as_deref().is_none_or(|identity| {
            snapshot
                .task_lists
                .iter()
                .any(|task_list| task_list.id == identity)
        });
        if !identity_exists && editor.error.is_none() {
            editor.error = Some("Список больше не доступен. Обновите данные.".to_owned());
        }
        if editor.delete_confirmation {
            if editor.saving {
                ui_dialog::show(
                    context,
                    "deleting-task-list",
                    "Удаление списка задач",
                    370.0,
                    |ui, layout| {
                        layout.body(ui, |ui| {
                            ui.horizontal(|ui| {
                                crate::ui_controls::busy_spinner(
                                    ui,
                                    self.palette,
                                    16.0,
                                    "Удаление списка задач",
                                );
                                ui.label("Проверяем удаление в Google Tasks…");
                            });
                        });
                    },
                );
                return;
            }
            let (confirm, cancel, _) = ui_dialog::confirm_delete(
                context,
                "delete-task-list",
                "Удалить список задач?",
                "Список и все задачи в нём будут удалены из Google Tasks.",
                "Удалить",
                identity_exists && status == WorkspaceUiStatus::Ready && !editor.saving,
            );
            if cancel {
                self.task_list_editor = None;
                return;
            }
            if confirm && let Some(identity) = editor.identity.clone() {
                editor.saving = true;
                intents.push(ProductIntent::DeleteTaskList { identity });
            }
            return;
        }

        let title = if editor.identity.is_some() {
            "Список задач"
        } else {
            "Новый список задач"
        };
        let mut close = false;
        let mut submit = false;
        let dialog = ui_dialog::show(context, "task-list-editor", title, 380.0, |ui, layout| {
            let enter = layout.body(ui, |ui| {
                ui.label(
                    ui_text(
                        TextRole::Body,
                        if editor.identity.is_some() {
                            "Измените название списка."
                        } else {
                            "Создайте список для задач Google Tasks."
                        },
                    )
                    .color(self.palette.text_secondary),
                );
                ui.add_space(12.0);
                let label = ui.label(
                    ui_text(TextRole::Section, "Название списка").color(self.palette.text_primary),
                );
                ui.add_space(2.0);
                let width = ui.available_width();
                let field = ui
                    .add_enabled(
                        !editor.saving,
                        ui_dialog::title_field(&mut editor.title, self.palette)
                            .font(ui_font(TextRole::Body))
                            .hint_text("Например, Работа")
                            .desired_width(width)
                            .margin(egui::Margin::symmetric(10, 7)),
                    )
                    .labelled_by(label.id);
                if let Some(error) = &editor.error {
                    ui.colored_label(Color32::from_rgb(180, 35, 24), error);
                }
                ui_dialog::submit_from_title(ui, &field, &mut editor.focus_title_on_open)
            });
            let can_submit = identity_exists
                && status == WorkspaceUiStatus::Ready
                && !editor.saving
                && !editor.title.trim().is_empty();
            let label = if editor.identity.is_some() {
                "Сохранить"
            } else {
                "Создать"
            };
            (submit, close) = layout.split_footer(
                ui,
                |ui| {
                    ui_dialog::primary_button(ui, label, can_submit).clicked()
                        || (can_submit && enter)
                },
                |ui| ui_dialog::dismiss_button(ui, "Отмена", !editor.saving).clicked(),
            );
        });

        if close || (!editor.saving && ui_dialog::escape_requested(&dialog)) {
            self.task_list_editor = None;
            return;
        }
        if submit {
            match task_list_form_data(&editor.title) {
                Ok(task_list) => {
                    editor.error = None;
                    editor.saving = true;
                    intents.push(ProductIntent::SaveTaskList {
                        identity: editor.identity.clone(),
                        task_list,
                    });
                }
                Err(error) => editor.error = Some(error.to_owned()),
            }
        }
    }

    fn show_task_editor(
        &mut self,
        context: &egui::Context,
        snapshot: &WorkspaceSnapshot,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) {
        let Some(editor) = self.task_editor.as_mut() else {
            return;
        };
        if editor.delete_confirmation {
            let (confirm, cancel, _) = ui_dialog::confirm_delete(
                context,
                "delete-task",
                "Удалить задачу?",
                "Задача будет удалена из Google Tasks.",
                "Удалить",
                status == WorkspaceUiStatus::Ready && !editor.saving,
            );
            if cancel {
                if editor.delete_from_menu {
                    self.task_editor = None;
                } else {
                    editor.delete_confirmation = false;
                }
                return;
            }
            if confirm && let Some(identity) = editor.identity.clone() {
                editor.saving = true;
                editor.delete_confirmation = false;
                intents.push(ProductIntent::DeleteTask { identity });
            }
            return;
        }
        if editor.delete_from_menu {
            ui_dialog::show(
                context,
                "deleting-task",
                "Удаление задачи",
                330.0,
                |ui, layout| {
                    layout.body(ui, |ui| {
                        ui.horizontal(|ui| {
                            crate::ui_controls::busy_spinner(
                                ui,
                                self.palette,
                                16.0,
                                "Удаление задачи",
                            );
                            ui.label("Проверяем удаление в Google Tasks…");
                        });
                    });
                },
            );
            return;
        }
        if editor.identity.is_none()
            && editor.task_list_id.as_deref().is_none_or(|selected| {
                !snapshot
                    .task_lists
                    .iter()
                    .any(|list| list.id.as_str() == selected)
            })
        {
            editor.task_list_id = self
                .selected_task_list_id
                .as_deref()
                .filter(|selected| {
                    snapshot
                        .task_lists
                        .iter()
                        .any(|list| list.id.as_str() == *selected)
                })
                .map(str::to_owned)
                .or_else(|| snapshot.task_lists.first().map(|list| list.id.clone()));
        }
        let mut close = false;
        let mut submit = false;
        let mut request_delete = false;
        let title = if editor.identity.is_some() {
            "Редактирование задачи"
        } else {
            "Новая задача"
        };
        let dialog = ui_dialog::show(context, "task-editor", title, 460.0, |ui, layout| {
            let requested_enter = layout.body(ui, |ui| {
                if snapshot.task_lists.is_empty() {
                    ui.label("Сначала создайте список задач в Google.");
                    return false;
                }
                if status != WorkspaceUiStatus::Ready {
                    ui.label(
                        "Подключите Google и дождитесь синхронизации, чтобы сохранить задачу.",
                    );
                }

                let selected_title = snapshot
                    .task_lists
                    .iter()
                    .find(|list| editor.task_list_id.as_deref() == Some(list.id.as_str()))
                    .map_or("Выберите список", |list| list.title.as_str());
                if editor.identity.is_some() {
                    // Moving an existing task is a separate operation.
                    let list_label = ui.label("Список");
                    ui.label(crate::ui_typography::text(
                        TextRole::Emphasis,
                        selected_title,
                    ))
                    .labelled_by(list_label.id);
                } else {
                    ui_dialog::selector(
                        ui,
                        "Список",
                        Icon::List,
                        selected_title,
                        !editor.saving,
                        |ui| {
                            for list in &snapshot.task_lists {
                                if crate::ui_controls::menu_choice(
                                    ui,
                                    self.palette,
                                    &list.title,
                                    editor.task_list_id.as_deref() == Some(list.id.as_str()),
                                )
                                .clicked()
                                {
                                    editor.task_list_id = Some(list.id.clone());
                                    ui.close();
                                }
                            }
                        },
                    );
                }
                ui.add_space(5.0);
                let title_label =
                    ui.label(crate::ui_typography::text(TextRole::Section, "Название"));
                let width = ui.available_width();
                let title_field = ui
                    .add_enabled(
                        !editor.saving,
                        ui_dialog::title_field(&mut editor.title, self.palette)
                            .desired_width(width)
                            .hint_text("Название задачи"),
                    )
                    .labelled_by(title_label.id);
                ui.add_space(5.0);
                let notes_label =
                    ui.label(crate::ui_typography::text(TextRole::Section, "Заметки"));
                ui.add_enabled_ui(!editor.saving, |ui| {
                    ui.add_sized(
                        [ui.available_width(), 76.0],
                        egui::TextEdit::multiline(&mut editor.notes)
                            .hint_text("Необязательно")
                            .background_color(self.palette.canvas)
                            .margin(egui::Margin::symmetric(8, 5)),
                    )
                    .labelled_by(notes_label.id);
                });
                ui.add_space(5.0);
                let due_label = ui.label(crate::ui_typography::text(TextRole::Section, "Срок"));
                ui.add_enabled_ui(!editor.saving, |ui| {
                    ui.add(
                        ui_dialog::text_field(&mut editor.due, self.palette)
                            .desired_width(ui.available_width())
                            .hint_text("ГГГГ-ММ-ДД, необязательно"),
                    )
                    .labelled_by(due_label.id);
                });
                ui.add_space(4.0);
                ui.add_enabled_ui(!editor.saving, |ui| {
                    let was_enabled = editor.local_reminder_enabled;
                    crate::ui_controls::checkbox(
                        ui,
                        self.palette,
                        &mut editor.local_reminder_enabled,
                        "Локальное напоминание",
                        true,
                    );
                    if editor.local_reminder_enabled
                        && !was_enabled
                        && editor.local_reminder_at.is_empty()
                    {
                        editor.local_reminder_at = (environment.now + Duration::hours(1))
                            .with_timezone(&environment.time_zone)
                            .format("%Y-%m-%d %H:%M:%S")
                            .to_string();
                    }
                    if editor.local_reminder_enabled {
                        let label = ui.label("Дата и время на этом устройстве");
                        ui.add(
                            ui_dialog::text_field(&mut editor.local_reminder_at, self.palette)
                                .desired_width(ui.available_width())
                                .hint_text("ГГГГ-ММ-ДД ЧЧ:ММ:СС"),
                        )
                        .labelled_by(label.id);
                    }
                });
                if let Some(error) = &editor.error {
                    ui.colored_label(Color32::from_rgb(180, 35, 24), error);
                }
                ui_dialog::submit_from_title(ui, &title_field, &mut editor.focus_title_on_open)
            });
            if snapshot.task_lists.is_empty() {
                close = layout
                    .split_footer(
                        ui,
                        |_| (),
                        |ui| ui_dialog::dismiss_button(ui, "Закрыть", true).clicked(),
                    )
                    .1;
                return;
            }
            let can_submit = status == WorkspaceUiStatus::Ready
                && !editor.saving
                && editor.task_list_id.as_deref().is_some_and(|selected| {
                    snapshot
                        .task_lists
                        .iter()
                        .any(|list| list.id.as_str() == selected)
                })
                && !editor.title.trim().is_empty();
            let (_, dismissed) = layout.split_footer(
                ui,
                |ui| {
                    submit = ui_dialog::primary_button(ui, "Сохранить", can_submit).clicked()
                        || (can_submit && requested_enter);
                    if editor.identity.is_some()
                        && ui_dialog::button(
                            ui,
                            "Удалить",
                            status == WorkspaceUiStatus::Ready && !editor.saving,
                        )
                        .clicked()
                    {
                        request_delete = true;
                    }
                },
                |ui| ui_dialog::dismiss_button(ui, "Отмена", !editor.saving).clicked(),
            );
            close = dismissed;
        });

        if close || (!editor.saving && ui_dialog::escape_requested(&dialog)) {
            self.task_editor = None;
            return;
        }
        if submit {
            let Some(task_list_id) = editor.task_list_id.clone() else {
                editor.error = Some("Выберите список задач.".to_owned());
                return;
            };
            match task_form_data_with_reminder(
                &editor.title,
                &editor.notes,
                &editor.due,
                editor.local_reminder_enabled,
                &editor.local_reminder_at,
                environment.time_zone,
            ) {
                Ok(task) => {
                    editor.error = None;
                    editor.saving = true;
                    intents.push(ProductIntent::SaveTask {
                        identity: editor.identity.clone(),
                        task_list_id,
                        task,
                    });
                }
                Err(error) => editor.error = Some(error.to_owned()),
            }
        }
        if request_delete {
            editor.delete_confirmation = true;
        }
    }

    fn show_event_editor(
        &mut self,
        context: &egui::Context,
        snapshot: &WorkspaceSnapshot,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) {
        let Some(editor) = self.event_editor.as_mut() else {
            return;
        };
        if editor.delete_confirmation {
            let (confirm, cancel, _) = ui_dialog::confirm_delete(
                context,
                "delete-event",
                "Удалить событие?",
                "Событие будет удалено из Google Calendar.",
                "Удалить",
                status == WorkspaceUiStatus::Ready && !editor.saving,
            );
            if cancel {
                editor.delete_confirmation = false;
            }
            if confirm && let Some(identity) = editor.identity.clone() {
                editor.saving = true;
                editor.delete_confirmation = false;
                intents.push(ProductIntent::DeleteEvent { identity });
            }
            return;
        }
        if editor.identity.is_none()
            && editor.calendar_id.as_deref().is_none_or(|selected| {
                !snapshot
                    .calendars
                    .iter()
                    .any(|calendar| calendar.id.as_str() == selected && calendar.is_writable())
            })
        {
            editor.calendar_id = snapshot
                .calendars
                .iter()
                .find(|calendar| calendar.is_writable())
                .map(|calendar| calendar.id.clone());
        }
        let writable_calendars = snapshot
            .calendars
            .iter()
            .filter(|calendar| calendar.is_writable())
            .collect::<Vec<_>>();
        let mut close = false;
        let mut submit = false;
        let mut request_delete = false;
        let title = if editor.identity.is_some() {
            "Редактирование события"
        } else {
            "Новое событие"
        };
        let dialog = ui_dialog::show(context, "event-editor", title, 460.0, |ui, layout| {
            let requested_enter = layout.body(ui, |ui| {
                if writable_calendars.is_empty() {
                    ui.label("Нет календарей, в которые можно добавить событие.");
                    return false;
                }
                if status != WorkspaceUiStatus::Ready {
                    ui.label(
                        "Подключите Google и дождитесь синхронизации, чтобы сохранить событие.",
                    );
                }

                let calendar_title = writable_calendars
                    .iter()
                    .find(|calendar| editor.calendar_id.as_deref() == Some(calendar.id.as_str()))
                    .map(|calendar| calendar.title.as_str())
                    .unwrap_or("Выберите календарь");
                ui_dialog::selector(
                    ui,
                    "Календарь",
                    Icon::Calendar,
                    calendar_title,
                    !editor.saving && editor.identity.is_none(),
                    |ui| {
                        for calendar in &writable_calendars {
                            let selected =
                                editor.calendar_id.as_deref() == Some(calendar.id.as_str());
                            if crate::ui_controls::menu_choice(
                                ui,
                                self.palette,
                                &calendar.title,
                                selected,
                            )
                            .clicked()
                            {
                                editor.calendar_id = Some(calendar.id.clone());
                                ui.close();
                            }
                        }
                    },
                );
                ui.add_space(6.0);
                let title_label = ui.label("Название");
                let width = ui.available_width();
                let title_field = ui
                    .add_enabled(
                        !editor.saving,
                        ui_dialog::title_field(&mut editor.title, self.palette)
                            .desired_width(width)
                            .hint_text("Название события"),
                    )
                    .labelled_by(title_label.id);
                ui.add_enabled_ui(!editor.saving, |ui| {
                    if crate::ui_controls::checkbox(
                        ui,
                        self.palette,
                        &mut editor.all_day,
                        "Весь день",
                        true,
                    )
                    .changed()
                    {
                        let (start, end) =
                            event_time_fields_for_mode(&editor.start, &editor.end, editor.all_day);
                        editor.start = start;
                        editor.end = end;
                        if editor.all_day {
                            editor.local_reminder_enabled = false;
                        }
                    }
                });
                let zone = editor.time_zone_id.parse().unwrap_or(environment.time_zone);
                let today = local_date(environment.now, zone);
                ui.add_enabled_ui(!editor.saving, |ui| {
                    let old_start = editor.start.clone();
                    if ui_date_picker::field(
                        ui,
                        if editor.all_day {
                            "Начало"
                        } else {
                            "Начало (дата и время)"
                        },
                        &mut editor.start,
                        today,
                        environment.first_weekday,
                    ) {
                        adjust_end_after_selecting_start(editor, &old_start, zone);
                    }
                    ui_date_picker::field(
                        ui,
                        if editor.all_day {
                            "Последний день включительно"
                        } else {
                            "Окончание (дата и время)"
                        },
                        &mut editor.end,
                        today,
                        environment.first_weekday,
                    );
                });
                let active_zone = editor.time_zone_id.clone();
                ui_dialog::selector(
                    ui,
                    "Часовой пояс",
                    Icon::Clock,
                    &active_zone,
                    !editor.saving,
                    |ui| {
                        let mut choices = [
                            active_zone.clone(),
                            environment.time_zone.to_string(),
                            "America/Los_Angeles".to_owned(),
                            "America/New_York".to_owned(),
                            "Europe/Moscow".to_owned(),
                            "Europe/London".to_owned(),
                        ];
                        choices.sort();
                        let mut previous = None;
                        for zone in &choices {
                            if previous == Some(zone) {
                                continue;
                            }
                            previous = Some(zone);
                            if crate::ui_controls::menu_choice(
                                ui,
                                self.palette,
                                zone,
                                zone == &active_zone,
                            )
                            .clicked()
                            {
                                editor.time_zone_id = zone.clone();
                                ui.close();
                            }
                        }
                    },
                );
                if let Some(error) = &editor.error {
                    ui.colored_label(Color32::from_rgb(180, 35, 24), error);
                }
                ui_dialog::submit_from_title(ui, &title_field, &mut editor.focus_title_on_open)
            });
            if writable_calendars.is_empty() {
                close = layout
                    .split_footer(
                        ui,
                        |_| (),
                        |ui| ui_dialog::dismiss_button(ui, "Закрыть", true).clicked(),
                    )
                    .1;
                return;
            }
            let can_submit = status == WorkspaceUiStatus::Ready
                && !editor.saving
                && editor.calendar_id.as_deref().is_some_and(|selected| {
                    writable_calendars
                        .iter()
                        .any(|calendar| calendar.id.as_str() == selected)
                })
                && !editor.title.trim().is_empty();
            let (_, dismissed) = layout.split_footer(
                ui,
                |ui| {
                    submit = ui_dialog::primary_button(ui, "Сохранить", can_submit).clicked()
                        || (can_submit && requested_enter);
                    if editor.identity.is_some()
                        && ui_dialog::button(
                            ui,
                            "Удалить",
                            status == WorkspaceUiStatus::Ready && !editor.saving,
                        )
                        .clicked()
                    {
                        request_delete = true;
                    }
                },
                |ui| ui_dialog::dismiss_button(ui, "Отмена", !editor.saving).clicked(),
            );
            close = dismissed;
        });

        if close || (!editor.saving && ui_dialog::escape_requested(&dialog)) {
            self.event_editor = None;
            return;
        }
        if submit {
            let Some(calendar_id) = editor.calendar_id.clone() else {
                editor.error = Some("Выберите календарь для записи.".to_owned());
                return;
            };
            match event_form_data(
                &editor.title,
                &editor.start,
                &editor.end,
                editor.all_day,
                &editor.time_zone_id,
            ) {
                Ok(event) => {
                    match event_reminder_fire_date(
                        editor.local_reminder_enabled,
                        &editor.local_reminder_at,
                        environment.time_zone,
                        environment.now,
                    ) {
                        Ok(local_reminder_at) => {
                            editor.error = None;
                            editor.saving = true;
                            intents.push(event_save_intent(
                                editor.identity.clone(),
                                calendar_id,
                                event,
                                local_reminder_at,
                            ));
                        }
                        Err(error) => editor.error = Some(error.to_owned()),
                    }
                }
                Err(error) => editor.error = Some(error.to_owned()),
            }
        }
        if request_delete {
            editor.delete_confirmation = true;
        }
    }

    fn show_tasks(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &WorkspaceSnapshot,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) {
        ui.style_mut().interaction.selectable_labels = false;
        if status == WorkspaceUiStatus::Loading {
            ui.horizontal(|ui| {
                crate::ui_controls::busy_spinner(ui, self.palette, 16.0, "Загрузка задач");
                ui.label("Загружаем данные…");
            });
        }
        self.show_sync_banner(ui, status);
        let row_height = 34.0;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), row_height),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let title = self
                    .selected_task_list_id
                    .as_deref()
                    .and_then(|id| snapshot.task_lists.iter().find(|list| list.id == id))
                    .map_or("Все доски", |list| list.title.as_str());
                crate::ui_controls::toolbar_menu(
                    ui,
                    self.palette,
                    Icon::Board,
                    title,
                    205.0,
                    |ui| {
                        let all = self.selected_task_list_id.is_none();
                        if crate::ui_controls::menu_choice(ui, self.palette, "Все доски", all)
                            .clicked()
                        {
                            if !all {
                                self.selected_task_list_id = None;
                                intents.push(ProductIntent::SelectTaskList(None));
                            }
                            ui.close();
                        }
                        for list in self.task_preferences.ordered_boards(&snapshot.task_lists) {
                            let selected = self.selected_task_list_id.as_deref() == Some(&list.id);
                            if crate::ui_controls::menu_choice(
                                ui,
                                self.palette,
                                &list.title,
                                selected,
                            )
                            .clicked()
                            {
                                if !selected {
                                    self.selected_task_list_id = Some(list.id.clone());
                                    intents
                                        .push(ProductIntent::SelectTaskList(Some(list.id.clone())));
                                }
                                ui.close();
                            }
                        }
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if styled_icon_text_button(
                        ui,
                        self.palette,
                        Icon::Plus,
                        "Создать задачу",
                        IconTextButtonStyle::PrimaryAction,
                        status == WorkspaceUiStatus::Ready && !snapshot.task_lists.is_empty(),
                    )
                    .clicked()
                    {
                        self.create_workspace_item(snapshot, environment, status);
                    }
                });
            },
        );
        ui.add_space(1.0);
        let filters = [
            TaskWorkspaceFilter::All,
            TaskWorkspaceFilter::Today,
            TaskWorkspaceFilter::Upcoming,
            TaskWorkspaceFilter::Overdue,
            TaskWorkspaceFilter::WithoutDue,
        ]
        .map(|filter| (filter, task_filter_label(filter)));
        let current_filter = self.task_filter;
        let palette = self.palette;
        let render_filters = |ui: &mut egui::Ui| {
            crate::ui_controls::sliding_segments(
                ui,
                "task-date-filter",
                palette,
                &filters,
                current_filter,
            )
        };
        let filter =
            if ui.available_width() >= crate::ui_controls::segmented_width(ui, &filters) + 253.0 {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), row_height),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let filter = render_filters(ui);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            self.show_task_view_controls(ui, snapshot, status, intents);
                        });
                        filter
                    },
                )
                .inner
            } else {
                // Keep the five-way selector intact, wrapping the independent menu
                // controls to the following line when the sidebar narrows the area.
                let filter = ui.horizontal(render_filters).inner;
                ui.add_space(1.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), row_height),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| self.show_task_view_controls(ui, snapshot, status, intents),
                );
                filter
            };
        if let Some(filter) = filter {
            self.task_filter = filter;
            intents.push(ProductIntent::SetTaskFilter(filter));
        }
        if self.completed_delete_in_progress {
            ui.horizontal(|ui| {
                crate::ui_controls::busy_spinner(
                    ui,
                    self.palette,
                    16.0,
                    "Удаление выполненных задач",
                );
                ui.label("Удаляем выполненные задачи…");
            });
        }
        ui.add_space(9.0);
        let filtered = task_policy::filtered_tasks(
            &snapshot.tasks,
            self.task_filter,
            self.selected_task_list_id.as_deref(),
            &self.task_search,
            local_date(environment.now, environment.time_zone),
        );
        let matching_ids: HashSet<_> = filtered
            .into_iter()
            .map(|task| task.selection_identity())
            .collect();

        let columns = task_policy::uses_column_board(self.task_presentation);
        let searching = !self.task_search.trim().is_empty();
        let scoped = searching || self.task_filter != TaskWorkspaceFilter::All;
        // An unmatched query/filter is represented once, before list or board
        // layouts can reserve the rest of the window for empty frames.
        if matching_ids.is_empty() && (scoped || !columns) {
            if status != WorkspaceUiStatus::Loading {
                let message = if scoped {
                    "Ничего не найдено"
                } else {
                    "Задач пока нет"
                };
                ui.label(ui_text(TextRole::Body, message).color(self.palette.text_secondary));
            }
            return;
        }

        if columns {
            let boards = self
                .task_preferences
                .ordered_boards(&snapshot.task_lists)
                .into_iter()
                .filter(|list| {
                    self.selected_task_list_id
                        .as_deref()
                        .is_none_or(|id| id == list.id)
                })
                .collect::<Vec<_>>();
            if boards.is_empty() {
                ui.label(
                    ui_text(TextRole::Body, "Списки задач не загружены")
                        .color(self.palette.text_secondary),
                );
                return;
            }
            let viewport_width = ui.available_width();
            let column_width =
                task_policy::board_column_width(viewport_width as f64, boards.len()) as f32;
            let scroll_needed = column_width * boards.len() as f32
                + 14.0 * boards.len().saturating_sub(1) as f32
                > viewport_width;
            let board_height = (ui.available_height() - 12.0).max(120.0);
            let board_scroll_style = ui.spacing().scroll;
            if scroll_needed {
                // Keep the original bottom gutter, but reveal the handle
                // only during wheel/trackpad activity or at the scrollbar.
                let scroll = &mut ui.spacing_mut().scroll;
                scroll.floating_allocated_width =
                    egui::style::ScrollStyle::solid().allocated_width();
                scroll.bar_width = egui::style::ScrollStyle::solid().bar_width;
            }
            let grouped_boards = task_policy::board_groups(&snapshot.tasks, &snapshot.task_lists);
            egui::ScrollArea::horizontal()
                .id_salt("task-board-horizontal-viewport")
                .max_width(viewport_width)
                .auto_shrink([false, false])
                .scroll_bar_visibility(if scroll_needed {
                    egui::scroll_area::ScrollBarVisibility::AlwaysVisible
                } else {
                    egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
                })
                .show(ui, |ui| {
                    ui.spacing_mut().scroll = board_scroll_style;
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 14.0;
                        for task_list in boards {
                            let Some(board) = grouped_boards
                                .iter()
                                .find(|board| board.board.id == task_list.id)
                            else {
                                continue;
                            };
                            let destination_list_id = board.board.id.clone();
                            let sort_mode = self.task_sort();
                            let board_ui = workspace_card(self.palette)
                                .shadow(egui::Shadow {
                                    offset: [0, 1],
                                    blur: 5,
                                    spread: 0,
                                    color: Color32::from_black_alpha(7),
                                })
                                .show(ui, |ui| {
                                    ui.vertical(|ui| {
                                        ui.set_width(column_width - 26.0);
                                        ui.allocate_ui_with_layout(
                                            egui::vec2(ui.available_width(), 28.0),
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                icon_menu_button(
                                                    ui,
                                                    Icon::More,
                                                    "Действия списка",
                                                    |ui| {
                                                        if ui
                                                            .add_enabled(
                                                                status == WorkspaceUiStatus::Ready,
                                                                egui::Button::new(
                                                                    "Переименовать список",
                                                                ),
                                                            )
                                                            .on_hover_cursor(
                                                                egui::CursorIcon::PointingHand,
                                                            )
                                                            .clicked()
                                                        {
                                                            self.edit_task_list(board.board);
                                                            ui.close();
                                                        }
                                                    },
                                                );
                                                ui.label(
                                                    ui_text(
                                                        TextRole::Tiny,
                                                        board.tasks.len().to_string(),
                                                    )
                                                    .color(self.palette.text_secondary),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::left_to_right(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.spacing_mut().item_spacing.x = 2.0;
                                                        let (icon, _) = ui.allocate_exact_size(
                                                            egui::vec2(
                                                                TASK_LEADING_ICON_GUTTER,
                                                                17.0,
                                                            ),
                                                            egui::Sense::hover(),
                                                        );
                                                        paint_icon(
                                                            ui.painter(),
                                                            egui::Rect::from_center_size(
                                                                icon.center(),
                                                                egui::vec2(14.0, 17.0),
                                                            ),
                                                            Icon::Board,
                                                            board_source_color(&board.board.id),
                                                        );
                                                        ui.add(
                                                            egui::Label::new(ui_text(
                                                                TextRole::Emphasis,
                                                                &board.board.title,
                                                            ))
                                                            .truncate(),
                                                        );
                                                    },
                                                );
                                            },
                                        );
                                        ui.add_space(4.0);
                                        if icon_text_button(
                                            ui,
                                            self.palette,
                                            Icon::Plus,
                                            "Добавить задачу",
                                            false,
                                            status == WorkspaceUiStatus::Ready,
                                        )
                                        .clicked()
                                        {
                                            self.create_task_on_board(Some(board.board.id.clone()));
                                        }
                                        ui.add_space(5.0);
                                        let visible: Vec<_> = TaskOrdering::sorted(
                                            &board
                                                .tasks
                                                .iter()
                                                .map(|task| (*task).clone())
                                                .collect::<Vec<_>>(),
                                            sort_mode,
                                        )
                                        .into_iter()
                                        .filter(|task| {
                                            matching_ids.contains(&task.selection_identity())
                                        })
                                        .collect();
                                        egui::ScrollArea::vertical()
                                            .id_salt(("task-board-body", &board.board.id))
                                            .max_height((board_height - 82.0).max(72.0))
                                            .auto_shrink([false, false])
                                            .show(ui, |ui| {
                                                if sort_mode == TaskSortMode::Date {
                                                    for (label, tasks) in task_policy::groups(
                                                        &visible,
                                                        local_date(
                                                            environment.now,
                                                            environment.time_zone,
                                                        ),
                                                    ) {
                                                        if tasks.is_empty() {
                                                            continue;
                                                        }
                                                        let color = match label {
                                                            "Просрочено" => {
                                                                self.palette.overdue
                                                            }
                                                            "Сегодня" => self.palette.accent,
                                                            _ => self.palette.text_secondary,
                                                        };
                                                        ui.add_space(5.0);
                                                        ui.label(
                                                            RichText::new(label)
                                                                .size(12.0)
                                                                .strong()
                                                                .color(color),
                                                        );
                                                        for (visual_index, task) in
                                                            tasks.into_iter().enumerate()
                                                        {
                                                            show_task_row_with_drag(
                                                                ui,
                                                                task,
                                                                visual_index,
                                                                self.is_task_favorite(&task.id),
                                                                environment,
                                                                sort_mode,
                                                                true,
                                                                intents,
                                                            );
                                                            ui.add_space(1.0);
                                                        }
                                                    }
                                                } else {
                                                    for (visual_index, task) in
                                                        visible.iter().enumerate()
                                                    {
                                                        show_task_row_with_drag(
                                                            ui,
                                                            task,
                                                            visual_index,
                                                            self.is_task_favorite(&task.id),
                                                            environment,
                                                            sort_mode,
                                                            true,
                                                            intents,
                                                        );
                                                        ui.add_space(1.0);
                                                    }
                                                }
                                            });
                                    });
                                });
                            let target = &board_ui.response;
                            let can_drop = target
                                .dnd_hover_payload::<TaskDragPayload>()
                                .as_deref()
                                .is_some_and(|payload| {
                                    task_move_to_board_intent(payload, &destination_list_id)
                                        .is_some()
                                });
                            if can_drop {
                                ui.painter().rect_stroke(
                                    target.rect.shrink(1.0),
                                    10.0,
                                    egui::Stroke::new(1.0, self.palette.accent),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let dropped = can_drop
                                .then(|| target.dnd_release_payload::<TaskDragPayload>())
                                .flatten();

                            if let Some(payload) = dropped.as_deref()
                                && let Some(intent) =
                                    task_move_to_board_intent(payload, &destination_list_id)
                            {
                                intents.push(intent);
                            }
                        }
                    });
                });
            ui.spacing_mut().scroll = board_scroll_style;
        } else {
            let selected_tasks: Vec<_> = snapshot
                .tasks
                .iter()
                .filter(|task| matching_ids.contains(&task.selection_identity()))
                .cloned()
                .collect();
            let sort_mode = self.task_sort();
            let ordered = TaskOrdering::sorted(&selected_tasks, sort_mode);
            workspace_card(self.palette).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (visual_index, task) in ordered.iter().enumerate() {
                            show_task_row_with_drag(
                                ui,
                                task,
                                visual_index,
                                self.is_task_favorite(&task.id),
                                environment,
                                sort_mode,
                                false,
                                intents,
                            );
                            ui.separator();
                        }
                    });
            });
        }
    }

    fn show_task_view_controls(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &WorkspaceSnapshot,
        status: WorkspaceUiStatus,
        intents: &mut Vec<ProductIntent>,
    ) {
        use crate::ui_controls::{
            MenuActionTone, menu_action, menu_choice, menu_heading, toolbar_menu,
        };

        let (menu, _) = toolbar_menu(
            ui,
            self.palette,
            Icon::Settings,
            "Настроить",
            205.0,
            |ui| {
                menu_heading(ui, self.palette, "Порядок");
                for sort in [
                    TaskSortMode::Manual,
                    TaskSortMode::Date,
                    TaskSortMode::Title,
                ] {
                    let selected = self.task_preferences.unified_sort_mode() == sort;
                    if menu_choice(ui, self.palette, sort.title(), selected).clicked() {
                        if !selected {
                            self.task_preferences.set_all_tasks_sort_mode(sort);
                            for list in &snapshot.task_lists {
                                self.task_preferences.set_sort_mode(&list.id, sort);
                            }
                            intents.push(ProductIntent::SetTaskSort(sort));
                        }
                        ui.close();
                    }
                }
                ui.add_space(3.0);
                ui.separator();
                ui.add_space(3.0);
                let completed_identities =
                    completed_task_identities(snapshot, self.selected_task_list_id.as_deref());
                let request_button = menu_action(
                    ui,
                    self.palette,
                    Icon::Trash,
                    "Удалить выполненные",
                    status == WorkspaceUiStatus::Ready
                        && !self.completed_delete_in_progress
                        && self.completed_delete_confirmation.is_none()
                        && !completed_identities.is_empty(),
                    MenuActionTone::Destructive,
                );
                #[cfg(test)]
                {
                    self.completed_delete_request_rect = request_button.rect;
                }
                if request_button.clicked() {
                    self.completed_delete_confirmation = Some(completed_identities);
                    ui.close();
                }
            },
        );
        #[cfg(test)]
        {
            self.task_options_menu_rect = menu.rect;
        }
        #[cfg(not(test))]
        let _ = menu;

        let icon = match self.task_presentation {
            TaskWorkspacePresentation::List => Icon::List,
            TaskWorkspacePresentation::Columns => Icon::Board,
        };
        toolbar_menu(
            ui,
            self.palette,
            icon,
            task_presentation_label(self.task_presentation),
            138.0,
            |ui| {
                for presentation in [
                    TaskWorkspacePresentation::List,
                    TaskWorkspacePresentation::Columns,
                ] {
                    let selected = self.task_presentation == presentation;
                    if menu_choice(
                        ui,
                        self.palette,
                        task_presentation_label(presentation),
                        selected,
                    )
                    .clicked()
                    {
                        if !selected {
                            self.set_task_presentation(presentation);
                            intents.push(ProductIntent::SetTaskPresentation(presentation));
                        }
                        ui.close();
                    }
                }
            },
        );
    }

    fn show_completed_task_delete_confirmation(
        &mut self,
        context: &egui::Context,
        snapshot: &WorkspaceSnapshot,
        intents: &mut Vec<ProductIntent>,
    ) {
        let Some(identities) = self.completed_delete_confirmation.as_ref() else {
            return;
        };
        let count = identities.len();
        let board_title = self
            .selected_task_list_id
            .as_deref()
            .and_then(|selected| snapshot.task_lists.iter().find(|list| list.id == selected))
            .map(|list| list.title.clone())
            .unwrap_or_else(|| "Все списки задач".to_owned());
        let (confirmed, cancelled, _confirm_rect) = ui_dialog::confirm_delete(
            context,
            "delete-all-completed-tasks",
            "Удалить выполненные задачи?",
            format!(
                "{board_title}: {count} задач будут удалены из Google.\nПоиск и фильтры не ограничивают этот набор."
            ),
            "Удалить",
            !self.completed_delete_in_progress,
        );
        #[cfg(test)]
        {
            self.completed_delete_confirm_rect = _confirm_rect;
        }
        if cancelled {
            self.completed_delete_confirmation = None;
        }
        if confirmed && let Some(identities) = self.completed_delete_confirmation.take() {
            self.completed_delete_in_progress = true;
            intents.push(ProductIntent::DeleteCompletedTasks { identities });
        }
    }

    fn show_sync_banner(&self, ui: &mut egui::Ui, status: WorkspaceUiStatus) {
        let message = match status {
            WorkspaceUiStatus::Loading
            | WorkspaceUiStatus::SigningIn
            | WorkspaceUiStatus::Demo
            | WorkspaceUiStatus::Ready => return,
            WorkspaceUiStatus::SetupRequired => {
                "Войдите в Google, чтобы загрузить календари и задачи"
            }
            WorkspaceUiStatus::Offline => "Нет сети · отображаются сохранённые данные",
            WorkspaceUiStatus::VerificationRequired => {
                "Нужно проверить предыдущее изменение в Google. Нажмите «Обновить», чтобы повторить проверку."
            }
            WorkspaceUiStatus::Stale => "Показаны ранее загруженные данные · обновите календарь",
            WorkspaceUiStatus::Failed => "Не удалось обновить данные · проверьте подключение",
        };
        ui.label(RichText::new(message).color(self.palette.text_secondary));
    }
}

fn workspace_card(palette: UiPalette) -> egui::Frame {
    egui::Frame::new()
        .fill(palette.surface)
        .stroke(egui::Stroke::new(1.0, palette.divider))
        .corner_radius(10)
        .inner_margin(egui::Margin::same(12))
}

fn settings_card<R>(
    ui: &mut egui::Ui,
    palette: UiPalette,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    workspace_card(palette)
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 5.0;
            contents(ui)
        })
}

fn icon_text_button(
    ui: &mut egui::Ui,
    palette: UiPalette,
    icon: Icon,
    title: &str,
    prominent: bool,
    enabled: bool,
) -> egui::Response {
    styled_icon_text_button(
        ui,
        palette,
        icon,
        title,
        if prominent {
            IconTextButtonStyle::Prominent
        } else {
            IconTextButtonStyle::Plain
        },
        enabled,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IconTextButtonStyle {
    Plain,
    Prominent,
    PrimaryAction,
}

// Board emblem, Add glyph and task completion circles share a leading rail.
const TASK_LEADING_ICON_GUTTER: f32 = 24.0;

fn styled_icon_text_button(
    ui: &mut egui::Ui,
    palette: UiPalette,
    icon: Icon,
    title: &str,
    style: IconTextButtonStyle,
    enabled: bool,
) -> egui::Response {
    let prominent = style != IconTextButtonStyle::Plain;
    let enabled = enabled && ui.is_enabled();
    let text_tint = if enabled {
        palette.accent
    } else {
        palette.text_secondary
    };
    let text =
        ui.painter()
            .layout_no_wrap(title.to_owned(), ui_font(TextRole::Emphasis), text_tint);
    let (horizontal, height, radius) = match style {
        IconTextButtonStyle::Plain => (34.0, 24.0, 6.0),
        IconTextButtonStyle::Prominent => (34.0, 28.0, 6.0),
        IconTextButtonStyle::PrimaryAction => (32.0, 32.0, 9.0),
    };
    let size = egui::vec2(text.size().x + horizontal, height);
    let (rect, response) = ui.allocate_exact_size(
        size,
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let response = if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, title));
    let painter = ui.painter_at(rect);
    let background = if prominent {
        crate::ui_controls::soft_button_fill(palette, true, response.hovered() && enabled)
    } else if response.hovered() && enabled {
        crate::ui_controls::soft_button_fill(palette, false, true)
    } else {
        palette.surface
    };
    painter.rect_filled(
        rect,
        radius,
        if enabled { background } else { palette.canvas },
    );
    paint_icon(
        &painter,
        egui::Rect::from_center_size(
            rect.left_center() + egui::vec2(TASK_LEADING_ICON_GUTTER / 2.0, 0.0),
            egui::vec2(13.0, 13.0),
        ),
        icon,
        text_tint,
    );
    painter.galley(
        rect.left_center() + egui::vec2(23.0, -text.size().y / 2.0),
        text,
        text_tint,
    );
    response
}

fn toolbar_capsule(palette: UiPalette, radius: u8, margin: egui::Margin) -> egui::Frame {
    let light = palette.surface == Color32::WHITE;
    egui::Frame::new()
        .fill(color_over(
            palette.canvas,
            palette.surface,
            if light { 0.58 } else { 0.32 },
        ))
        .stroke(egui::Stroke::new(
            1.0,
            color_over(palette.divider, palette.surface, 0.75),
        ))
        .corner_radius(radius)
        .inner_margin(margin)
        .shadow(egui::Shadow {
            offset: [0, 1],
            blur: 4,
            spread: 0,
            color: Color32::from_black_alpha(if light { 12 } else { 38 }),
        })
}

fn toolbar_icon_button(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    enabled: bool,
) -> egui::Response {
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        widgets.inactive.bg_stroke = egui::Stroke::NONE;
        widgets.noninteractive.weak_bg_fill = Color32::TRANSPARENT;
        icon_button(ui, icon, label, enabled)
    })
    .inner
}

fn sidebar_toggle(ui: &mut egui::Ui, palette: UiPalette) -> bool {
    toolbar_capsule(palette, 17, egui::Margin::ZERO)
        .show(ui, |ui| {
            toolbar_icon_button(
                ui,
                Icon::Sidebar,
                "Показать или скрыть боковую панель",
                true,
            )
        })
        .inner
        .clicked()
}

fn drag_window_from(response: &egui::Response) {
    if response.drag_started_by(egui::PointerButton::Primary) {
        response
            .ctx
            .send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
}

const SIDEBAR_ACCOUNT_ROW_HEIGHT: f32 = 44.0;

fn toolbar_search_field(
    ui: &mut egui::Ui,
    width: f32,
    text: &mut String,
    hint: &str,
    palette: UiPalette,
) -> (egui::Response, bool) {
    const SEARCH_RADIUS: u8 = 14;
    const FIELD_PADDING_X: i8 = 9;
    const ICON_WIDTH: f32 = 13.0;
    const ITEM_GAP: f32 = 5.0;
    const CLEAR_WIDTH: f32 = 21.0;
    let has_query = !text.is_empty();
    let mut cleared = false;
    let field_width = width
        - 2.0 * f32::from(FIELD_PADDING_X)
        - ICON_WIDTH
        - ITEM_GAP
        - if has_query {
            CLEAR_WIDTH + ITEM_GAP
        } else {
            0.0
        };
    let panel = egui::Frame::new()
        .fill(color_over(palette.surface, palette.canvas, 0.72))
        .inner_margin(egui::Margin::symmetric(FIELD_PADDING_X, 4))
        .corner_radius(SEARCH_RADIUS)
        .show(ui, |ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(width - 2.0 * f32::from(FIELD_PADDING_X), 22.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = ITEM_GAP;
                    let (icon, _) =
                        ui.allocate_exact_size(egui::vec2(ICON_WIDTH, 16.0), egui::Sense::hover());
                    paint_icon(ui.painter(), icon, Icon::Search, palette.text_secondary);
                    let response = ui.add(
                        egui::TextEdit::singleline(text)
                            .hint_text(hint)
                            .desired_width(field_width.max(48.0))
                            .min_size(egui::vec2(field_width.max(48.0), 22.0))
                            .align(egui::Align2::LEFT_CENTER)
                            .margin(egui::Margin::ZERO)
                            .frame(egui::Frame::NONE),
                    );
                    if has_query
                        && crate::ui_icons::compact_icon_button(
                            ui,
                            Icon::Close,
                            "Очистить поиск",
                            CLEAR_WIDTH,
                        )
                        .clicked()
                    {
                        text.clear();
                        cleared = true;
                    }
                    response
                },
            )
            .inner
        });
    if panel.inner.has_focus() {
        ui.painter().rect_stroke(
            panel.response.rect,
            SEARCH_RADIUS,
            egui::Stroke::new(1.0, palette.accent),
            egui::StrokeKind::Inside,
        );
    }
    (panel.inner, cleared)
}

fn sidebar_account_footer(
    ui: &mut egui::Ui,
    palette: UiPalette,
    name: &str,
    status: &str,
    detail: &str,
    connected: bool,
    avatar_texture: Option<&egui::TextureHandle>,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), SIDEBAR_ACCOUNT_ROW_HEIGHT),
        egui::Sense::click(),
    );
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            ui.is_enabled(),
            format!("Настройки аккаунта. {name}. {status}. {detail}"),
        )
    });
    let painter = ui.painter_at(rect);
    painter.hline(
        rect.left() + 3.0..=rect.right() - 3.0,
        rect.top(),
        crate::ui_controls::shell_divider(palette),
    );
    if response.hovered() {
        painter.rect_filled(
            rect.shrink(2.0),
            8.0,
            color_over(palette.selection, palette.canvas, 0.3),
        );
    }
    let avatar = egui::pos2(rect.left() + 22.0, rect.center().y + 1.0);
    if let Some(texture) = avatar_texture {
        let bounds = egui::Rect::from_center_size(avatar, egui::vec2(24.0, 24.0));
        painter.image(
            texture.id(),
            bounds,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.circle_filled(avatar, 11.0, palette.accent);
        paint_icon(
            &painter,
            egui::Rect::from_center_size(avatar, egui::vec2(15.0, 15.0)),
            Icon::Mail,
            palette.surface,
        );
    }
    painter.text(
        egui::pos2(rect.left() + 40.0, rect.center().y - 7.0),
        egui::Align2::LEFT_CENTER,
        name,
        ui_font(TextRole::Meta),
        palette.text_primary,
    );
    painter.circle_filled(
        egui::pos2(rect.left() + 43.0, rect.center().y + 9.0),
        2.8,
        if connected {
            palette.success
        } else {
            palette.text_secondary
        },
    );
    painter.text(
        egui::pos2(rect.left() + 50.0, rect.center().y + 9.0),
        egui::Align2::LEFT_CENTER,
        status,
        ui_font(TextRole::Tiny),
        palette.text_secondary,
    );
    paint_icon(
        &painter,
        egui::Rect::from_center_size(
            egui::pos2(rect.right() - 12.0, rect.center().y),
            egui::vec2(12.0, 12.0),
        ),
        Icon::ChevronRight,
        palette.text_secondary,
    );
    response.clicked()
}

fn source_selection(palette: UiPalette) -> Color32 {
    color_over(palette.selection, palette.canvas, 0.65)
}

fn paint_source_stripe(painter: &egui::Painter, rect: egui::Rect, accent: Color32) {
    painter.rect_filled(
        egui::Rect::from_min_max(
            rect.min + egui::vec2(0.0, 3.0),
            egui::pos2(rect.left() + 3.0, rect.bottom() - 3.0),
        ),
        2.0,
        accent,
    );
}

fn board_source_color(id: &str) -> Color32 {
    let palette = [
        Color32::from_rgb(11, 87, 208),
        Color32::from_rgb(136, 91, 24),
        Color32::from_rgb(174, 76, 80),
        Color32::from_rgb(49, 114, 106),
        Color32::from_rgb(104, 85, 145),
    ];
    let hash = id.bytes().fold(0usize, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(byte as usize)
    });
    palette[hash % palette.len()]
}

fn calendar_source_row(
    ui: &mut egui::Ui,
    palette: UiPalette,
    calendar: &CalendarInfo,
    selected: bool,
    visible: bool,
) -> bool {
    let (row, mut response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 33.0), egui::Sense::click());
    response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let toggled = response.clicked();
    let shown = visible ^ toggled;
    if toggled {
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::CheckBox,
            response.enabled(),
            shown,
            format!("Показывать календарь {}", calendar.title),
        )
    });

    let painter = ui.painter_at(row);
    let fill = if selected || toggled {
        source_selection(palette)
    } else if response.hovered() {
        color_over(palette.selection, palette.canvas, 0.34)
    } else {
        Color32::TRANSPARENT
    };
    painter.rect_filled(row, 6.0, fill);
    if selected || toggled {
        paint_source_stripe(&painter, row, palette.accent);
    }
    let dot = row.left_center() + egui::vec2(15.0, 0.0);
    let color = calendar_source_color(Some(calendar)).unwrap_or(palette.accent);
    painter.circle_filled(dot, 4.5, color);

    let text_left = row.left() + 31.0;
    let check = egui::Rect::from_center_size(
        row.right_center() - egui::vec2(14.0, 0.0),
        egui::vec2(14.0, 14.0),
    );
    let mut title_end = check.left() - 8.0;
    if !calendar.is_writable() {
        let lock = egui::Rect::from_center_size(
            check.left_center() - egui::vec2(12.0, 0.0),
            egui::vec2(11.0, 12.0),
        );
        paint_icon(&painter, lock, Icon::Lock, palette.text_secondary);
        title_end = lock.left() - 8.0;
    }
    let mut title = egui::text::LayoutJob::simple_format(
        calendar.title.clone(),
        egui::TextFormat::simple(ui_font(TextRole::Meta), palette.text_primary),
    );
    title.wrap.max_width = (title_end - text_left).max(1.0);
    title.wrap.max_rows = 1;
    let title = painter.layout_job(title);
    painter.galley(
        egui::pos2(text_left, row.center().y - title.size().y / 2.0),
        title,
        palette.text_primary,
    );
    // Shared paint only: the row stays one click target and one semantic checkbox.
    crate::ui_controls::paint_checkbox(&painter, check, palette, shown, response.enabled());
    if response.has_focus() {
        painter.rect_stroke(
            row.shrink(1.0),
            6.0,
            egui::Stroke::new(1.0, palette.accent),
            egui::StrokeKind::Inside,
        );
    }
    toggled
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarRowAction {
    Select,
    Rename,
    Delete,
}

fn sidebar_row(
    ui: &mut egui::Ui,
    palette: UiPalette,
    title: &str,
    selected: bool,
    icon: (Icon, Color32),
    is_source: bool,
) -> bool {
    sidebar_row_with_actions(ui, palette, title, selected, icon, is_source, false)
        == Some(SidebarRowAction::Select)
}

fn sidebar_row_with_actions(
    ui: &mut egui::Ui,
    palette: UiPalette,
    title: &str,
    selected: bool,
    icon: (Icon, Color32),
    is_source: bool,
    editable: bool,
) -> Option<SidebarRowAction> {
    let fill = if !selected {
        Color32::TRANSPARENT
    } else if is_source {
        source_selection(palette)
    } else {
        palette.selection
    };
    let (rect, row) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), if is_source { 33.0 } else { 35.0 }),
        egui::Sense::hover(),
    );
    let editable = editable && rect.width() >= 98.0;
    let select_rect = if editable {
        egui::Rect::from_min_max(rect.min, rect.right_bottom() - egui::vec2(56.0, 0.0))
    } else {
        rect
    };
    let select = ui
        .interact(select_rect, row.id.with("select"), egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    select.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, select.enabled(), selected, title)
    });
    let mut result = select.clicked().then_some(SidebarRowAction::Select);
    let actions = editable.then(|| {
        [
            (
                "Переименовать список",
                Icon::Edit,
                SidebarRowAction::Rename,
                42.0,
            ),
            (
                "Удалить список",
                Icon::Trash,
                SidebarRowAction::Delete,
                16.0,
            ),
        ]
        .map(|(label, icon, action, trailing)| {
            let target = egui::Rect::from_center_size(
                rect.right_center() - egui::vec2(trailing, 0.0),
                egui::vec2(24.0, 24.0),
            );
            let name = format!("{label} «{title}»");
            let response = ui
                .interact(target, row.id.with(label), egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(&name);
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, response.enabled(), &name)
            });
            if response.clicked() {
                result = Some(action);
            }
            (icon, action, response)
        })
    });
    let row_hovered = row.contains_pointer();
    let painter = ui.painter_at(rect);
    let background = if row_hovered && !selected {
        color_over(palette.selection, palette.canvas, 0.34)
    } else {
        fill
    };
    painter.rect_filled(rect, 7.0, background);
    if selected && is_source {
        paint_source_stripe(&painter, rect, palette.accent);
    }
    paint_icon(
        &painter,
        egui::Rect::from_center_size(
            egui::pos2(rect.left() + 21.0, rect.center().y),
            egui::vec2(16.0, 16.0),
        ),
        icon.0,
        icon.1,
    );
    let font = egui::FontId::proportional(if is_source { 12.0 } else { 14.0 });
    let text_left = rect.left() + 38.0;
    let mut text = egui::text::LayoutJob::simple_format(
        title.to_owned(),
        egui::TextFormat::simple(font, palette.text_primary),
    );
    text.wrap.max_width = (select_rect.right() - text_left - 8.0).max(1.0);
    text.wrap.max_rows = 1;
    let text = painter.layout_job(text);
    painter.galley(
        egui::pos2(text_left, rect.center().y - text.size().y / 2.0),
        text,
        palette.text_primary,
    );
    if select.has_focus() {
        painter.rect_stroke(
            select_rect.shrink(1.0),
            7.0,
            egui::Stroke::new(1.0, palette.accent),
            egui::StrokeKind::Inside,
        );
    }
    if let Some(actions) = actions
        && (row_hovered
            || select.has_focus()
            || actions
                .iter()
                .any(|(_, _, response)| response.hovered() || response.has_focus()))
    {
        for (icon, action, response) in actions {
            let ink = if action == SidebarRowAction::Delete {
                palette.overdue
            } else {
                palette.accent
            };
            if response.hovered() {
                painter.rect_filled(response.rect, 5.0, ink.gamma_multiply(0.13));
            }
            if response.has_focus() {
                painter.rect_stroke(
                    response.rect,
                    5.0,
                    egui::Stroke::new(1.0, ink),
                    egui::StrokeKind::Inside,
                );
            }
            paint_icon(
                &painter,
                egui::Rect::from_center_size(response.rect.center(), egui::Vec2::splat(15.0)),
                icon,
                ink,
            );
        }
    }
    result
}

fn workspace_shortcut_key(key: &str) -> Option<(egui::Key, bool)> {
    let normalized_key = key.to_ascii_lowercase();
    let [byte] = normalized_key.as_bytes() else {
        return None;
    };
    let (logical_key, implicit_shift) = match *byte {
        b'@' => ("2", true),
        b'#' => ("3", true),
        b'$' => ("4", true),
        b'%' => ("5", true),
        b'^' => ("6", true),
        b'&' => ("7", true),
        b'*' => ("8", true),
        b'(' => ("9", true),
        b')' => ("0", true),
        b'_' => ("-", true),
        b'"' => ("'", true),
        b'<' => (",", true),
        b'>' => (".", true),
        b'~' => ("`", true),
        b'!' => ("!", true),
        b'+' => ("+", true),
        b'{' => ("{", true),
        b'}' => ("}", true),
        b'|' => ("|", true),
        b':' => (":", true),
        b'?' => ("?", true),
        b'a'..=b'z'
        | b'0'..=b'9'
        | b'`'
        | b'-'
        | b'='
        | b'['
        | b']'
        | b'\\'
        | b';'
        | b','
        | b'.'
        | b'/'
        | b'\'' => (normalized_key.as_str(), false),
        _ => return None,
    };
    Some((egui::Key::from_name(logical_key)?, implicit_shift))
}

fn workspace_shortcut_modifiers_match(
    actual: egui::Modifiers,
    binding: &WorkspaceShortcutBinding,
    implicit_shift: bool,
) -> bool {
    actual.ctrl == binding.control
        && actual.command == binding.command
        && actual.mac_cmd == binding.command
        && actual.alt == binding.option
        && actual.shift == (binding.shift || implicit_shift)
}

fn event_reminder_fire_date(
    enabled: bool,
    value: &str,
    time_zone: Tz,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, &'static str> {
    if !enabled {
        return Ok(None);
    }
    let local = NaiveDateTime::parse_from_str(value.trim(), "%Y-%m-%d %H:%M:%S")
        .map_err(|_| "Укажите напоминание в формате YYYY-MM-DD HH:MM:SS.")?;
    let local = match time_zone.from_local_datetime(&local) {
        chrono::LocalResult::Single(value) => value,
        chrono::LocalResult::Ambiguous(_, _) => {
            return Err("Это местное время неоднозначно из-за перехода часов.");
        }
        chrono::LocalResult::None => {
            return Err("Это местное время не существует из-за перехода часов.");
        }
    };
    let fire_date = local.with_timezone(&Utc);
    if fire_date <= now {
        return Err("Укажите будущее время для локального напоминания.");
    }
    Ok(Some(fire_date))
}

fn event_save_intent(
    identity: Option<CalendarEventIdentity>,
    calendar_id: String,
    event: EventDraft,
    local_reminder_at: Option<DateTime<Utc>>,
) -> ProductIntent {
    ProductIntent::SaveEvent {
        identity,
        calendar_id,
        event,
        local_reminder_at,
    }
}

fn calendar_events_for_range(
    snapshot: &WorkspaceSnapshot,
    range: &CalendarDateRange,
    visible_ids: Option<&HashSet<String>>,
) -> Vec<CalendarEvent> {
    let entries = CalendarRangeCache::entries(snapshot);
    let selected: HashSet<_> = visible_ids.cloned().unwrap_or_else(|| {
        snapshot
            .calendars
            .iter()
            .map(|calendar| calendar.id.clone())
            .collect()
    });
    entries
        .iter()
        .filter(|entry| {
            entry.coverage.covers(range)
                && selected.iter().all(|id| entry.calendar_ids.contains(id))
        })
        .max_by_key(|entry| entry.fetched_at)
        .map(|entry| entry.events.clone())
        .unwrap_or_else(|| snapshot.events.clone())
}

fn calendar_range_is_covered(
    snapshot: &WorkspaceSnapshot,
    range: &CalendarDateRange,
    visible_ids: Option<&HashSet<String>>,
) -> bool {
    let selected: HashSet<_> = visible_ids.cloned().unwrap_or_else(|| {
        snapshot
            .calendars
            .iter()
            .map(|calendar| calendar.id.clone())
            .collect()
    });
    if snapshot.calendars.is_empty() {
        return false;
    }
    selected.is_empty()
        || CalendarRangeCache::entries(snapshot).iter().any(|entry| {
            entry.coverage.covers(range)
                && selected.iter().all(|id| entry.calendar_ids.contains(id))
        })
}

fn month_grid_slot(first: DateOnly, day: DateOnly, first_weekday: u32) -> usize {
    let first_weekday = if (1..=7).contains(&first_weekday) {
        first_weekday
    } else {
        2
    };
    let leading = (first.as_naive_date().weekday().number_from_sunday() + 7 - first_weekday) % 7;
    let days = (day.as_naive_date() - first.as_naive_date()).num_days();
    usize::try_from(days).unwrap_or_default() + leading as usize
}

fn calendar_stationary_click(response: &egui::Response, origin: egui::Pos2) -> Option<egui::Pos2> {
    let button = egui::PointerButton::Primary;
    let id = response.id.with("calendar-press-origin");
    let (pressed, released, scrolling) = response.ctx.input(|input| {
        (
            input.pointer.button_pressed(button),
            input.pointer.button_released(button),
            input.is_scrolling(),
        )
    });
    let initial = response.ctx.data_mut(|data| {
        if pressed && response.contains_pointer() {
            data.insert_temp(id, origin);
        }
        let initial = data.get_temp::<egui::Pos2>(id);
        if released || scrolling {
            data.remove::<egui::Pos2>(id);
        }
        initial
    });
    if scrolling
        || !response.clicked_by(button)
        || !initial.is_some_and(|start| start.distance(origin) <= 0.75)
    {
        return None;
    }
    response
        .interact_pointer_pos()
        .filter(|point| response.rect.contains(*point))
}

#[derive(Clone)]
struct CalendarDragOrigin {
    mode: CalendarPresentationMode,
    range_start: DateOnly,
    date: DateOnly,
    event: CalendarEvent,
    // Offset from the event's *actual* start, not the top of a clipped card.
    grabbed_after_start: Option<Duration>,
    resize: Option<(CalendarResizeEdge, f32)>,
}

#[derive(Clone, Copy)]
enum CalendarDropArea {
    Timed {
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    },
    Date {
        date: DateOnly,
        timed: bool,
    },
}

#[derive(Clone, Copy)]
struct CalendarDrop {
    area: CalendarDropArea,
    bounds: egui::Rect,
    visible: egui::Rect,
}

struct CalendarGridDrag {
    id: egui::Id,
    mode: CalendarPresentationMode,
    range_start: Option<DateOnly>,
    origin: Option<CalendarDragOrigin>,
    pointer: Option<egui::Pos2>,
    allowed: bool,
    down: bool,
    released: bool,
    target: Option<CalendarDrop>,
}

impl CalendarGridDrag {
    fn load(
        ui: &egui::Ui,
        mode: CalendarPresentationMode,
        projection: &CalendarWorkspaceProjection,
        allowed: bool,
    ) -> Self {
        let id = ui.make_persistent_id("calendar-event-drag");
        let range_start = projection.days.first().map(|day| day.date);
        let (pointer, down, released, cancelled) = ui.input(|input| {
            let primary = egui::PointerButton::Primary;
            (
                input.pointer.interact_pos(),
                input.pointer.button_down(primary),
                input.pointer.button_released(primary),
                input.key_pressed(egui::Key::Escape)
                    || input.is_scrolling()
                    || input
                        .events
                        .iter()
                        .any(|event| matches!(event, egui::Event::PointerGone)),
            )
        });
        let allowed = allowed && !cancelled && (down || released);
        let origin = if allowed {
            ui.data(|data| data.get_temp::<CalendarDragOrigin>(id))
                .filter(|origin| origin.mode == mode && Some(origin.range_start) == range_start)
        } else {
            None
        };
        Self {
            id,
            mode,
            range_start,
            origin,
            pointer,
            allowed,
            down,
            released,
            target: None,
        }
    }

    fn begin(
        &mut self,
        response: &egui::Response,
        event: &CalendarEvent,
        calendar: Option<&CalendarInfo>,
        date: DateOnly,
        timed: Option<(&crate::calendar_policy::CalendarDayInterval, f32)>,
    ) {
        if !self.allowed
            || self.origin.is_some()
            || event.recurring
            || !calendar.is_some_and(CalendarInfo::is_writable)
            || !response.drag_started_by(egui::PointerButton::Primary)
        {
            return;
        }
        let Some(range_start) = self.range_start else {
            return;
        };
        let grabbed_after_start = if let Some((interval, top)) = timed {
            let press = response.ctx.input(|input| input.pointer.press_origin());
            let (Some(press), Some(start)) = (press, event.start.instant) else {
                return;
            };
            let Some(grabbed_at) = calendar_canvas_instant(interval.start, press.y - top) else {
                return;
            };
            Some((grabbed_at - start.with_timezone(&Utc)).max(Duration::zero()))
        } else {
            None
        };
        self.origin = Some(CalendarDragOrigin {
            mode: self.mode,
            range_start,
            date,
            event: event.clone(),
            grabbed_after_start,
            resize: None,
        });
    }

    fn begin_resize(
        &mut self,
        response: &egui::Response,
        event: &CalendarEvent,
        calendar: Option<&CalendarInfo>,
        date: DateOnly,
        edge: CalendarResizeEdge,
    ) {
        if self.origin.is_some() {
            return;
        }
        let Some(press_y) = response
            .ctx
            .input(|input| input.pointer.press_origin())
            .map(|point| point.y)
        else {
            return;
        };
        self.begin(response, event, calendar, date, None);
        if let Some(origin) = &mut self.origin {
            origin.resize = Some((edge, press_y));
        }
    }

    fn offer(&mut self, area: CalendarDropArea, bounds: egui::Rect, clip: egui::Rect) {
        let visible = bounds.intersect(clip);
        if self.allowed
            && visible.is_positive()
            && self.pointer.is_some_and(|p| visible.contains(p))
        {
            self.target = Some(CalendarDrop {
                area,
                bounds,
                visible,
            });
        }
    }

    // Return whether a drag owned this gesture even if the drop was cancelled.
    fn finish(
        self,
        ui: &egui::Ui,
        environment: ProductUiEnvironment,
        projection: &CalendarWorkspaceProjection,
        calendars: &[CalendarInfo],
        intents: &mut Vec<ProductIntent>,
    ) -> bool {
        let origin = self.origin.filter(|origin| {
            calendars
                .iter()
                .any(|c| c.id == origin.event.calendar_id && c.is_writable())
                && projection
                    .days
                    .iter()
                    .find(|day| day.date == origin.date)
                    .is_some_and(|day| day.events.contains(&origin.event))
        });
        ui.data_mut(|data| {
            if self.allowed
                && self.down
                && !self.released
                && let Some(origin) = &origin
            {
                data.insert_temp(self.id, origin.clone());
            } else {
                data.remove::<CalendarDragOrigin>(self.id);
            }
        });
        let Some(origin) = origin else {
            return false;
        };
        let candidate = self.pointer.zip(self.target).and_then(|(pointer, target)| {
            let times = if origin.resize.is_some() {
                calendar_resize_times(&origin, target, pointer, environment.time_zone)
            } else {
                calendar_move_times(&origin, target, pointer, environment.time_zone)
            };
            times.map(|(start, end)| (target, start, end))
        });
        if let Some((target, start, end)) = candidate {
            if self.released {
                if let Some((edge, _)) = origin.resize {
                    let (old, draft) = match edge {
                        CalendarResizeEdge::Start => (origin.event.start.instant, &start),
                        CalendarResizeEdge::End => (origin.event.end.instant, &end),
                    };
                    if !old.is_some_and(|old| {
                        matches!(draft, EventTimeDraft::Timed { instant, .. } if *instant == old)
                    }) {
                        intents.push(ProductIntent::ResizeCalendarEvent {
                            edge,
                            identity: origin.event.identity(),
                            start,
                            end,
                        });
                    }
                } else {
                    intents.push(ProductIntent::MoveCalendarEvent {
                        identity: origin.event.identity(),
                        start,
                        end,
                    });
                }
            } else {
                let resizing = origin.resize.is_some();
                ui.ctx().set_cursor_icon(if resizing {
                    egui::CursorIcon::ResizeVertical
                } else {
                    egui::CursorIcon::Grabbing
                });
                paint_calendar_drop(
                    ui,
                    target,
                    &start,
                    &end,
                    environment,
                    origin.resize.map(|(edge, _)| edge),
                );
            }
        } else if self.down {
            ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
        }
        true
    }
}

fn calendar_canvas_instant(start: DateTime<Utc>, y: f32) -> Option<DateTime<Utc>> {
    if !y.is_finite() {
        return None;
    }
    let ms = (f64::from(y) * 60_000.0 / CalendarGridLayout::POINTS_PER_MINUTE).round() as i64;
    start.checked_add_signed(Duration::try_milliseconds(ms)?)
}

fn calendar_move_times(
    origin: &CalendarDragOrigin,
    target: CalendarDrop,
    pointer: egui::Pos2,
    zone: Tz,
) -> Option<(EventTimeDraft, EventTimeDraft)> {
    let event = &origin.event;
    if let (Some(start), Some(end)) = (event.start.date_only, event.end.date_only) {
        let CalendarDropArea::Date { date, .. } = target.area else {
            return None;
        };
        let delta = (date.as_naive_date() - origin.date.as_naive_date()).num_days();
        return (delta != 0 && end > start).then_some((
            EventTimeDraft::AllDay(start.checked_add_days(delta)?),
            EventTimeDraft::AllDay(end.checked_add_days(delta)?),
        ));
    }
    let old_start = event.start.instant?.with_timezone(&Utc);
    let old_end = event.end.instant?.with_timezone(&Utc);
    let length = old_end - old_start;
    if length <= Duration::zero() {
        return None;
    }
    let new_start = match target.area {
        CalendarDropArea::Timed { start, end } => {
            let grabbed_at = calendar_canvas_instant(start, pointer.y - target.bounds.top())?;
            let intended = grabbed_at.checked_sub_signed(origin.grabbed_after_start?)?;
            let local = intended.with_timezone(&zone);
            let seconds = i64::from(local.minute() % 15 * 60 + local.second());
            let snapped = intended.checked_add_signed(
                Duration::seconds(if seconds >= 450 {
                    900 - seconds
                } else {
                    -seconds
                }) - Duration::nanoseconds(i64::from(local.nanosecond())),
            )?;
            if snapped >= end || (snapped < start && origin.date == local_date(old_start, zone)) {
                return None;
            }
            snapped
        }
        CalendarDropArea::Date { date, timed: true } => {
            let delta = (date.as_naive_date() - origin.date.as_naive_date()).num_days();
            let local = old_start.with_timezone(&zone);
            let new_date = local
                .date_naive()
                .checked_add_signed(Duration::try_days(delta)?)?;
            let at = zone.from_local_datetime(&new_date.and_time(local.time()));
            // Preserve a specific fold when possible; never silently choose
            // another clock time for an ambiguous or nonexistent civil time.
            at.single()
                .or_else(|| {
                    [at.earliest(), at.latest()]
                        .into_iter()
                        .flatten()
                        .find(|candidate| candidate.offset().fix() == local.offset().fix())
                })?
                .with_timezone(&Utc)
        }
        CalendarDropArea::Date { timed: false, .. } => return None,
    };
    if new_start == old_start {
        return None;
    }
    let new_end = new_start.checked_add_signed(length)?;
    let display = |original: &crate::domain::EventTime, new_time: DateTime<Utc>| {
        let tz = original
            .time_zone_id
            .as_deref()
            .and_then(|id| id.parse::<Tz>().ok());
        let instant = if let Some(tz) = tz {
            new_time.with_timezone(&tz).fixed_offset()
        } else {
            new_time.with_timezone(original.instant?.offset())
        };
        Some(EventTimeDraft::Timed {
            instant,
            time_zone: original.time_zone_id.clone(),
        })
    };
    Some((
        display(&event.start, new_start)?,
        display(&event.end, new_end)?,
    ))
}

fn calendar_resize_times(
    origin: &CalendarDragOrigin,
    target: CalendarDrop,
    pointer: egui::Pos2,
    zone: Tz,
) -> Option<(EventTimeDraft, EventTimeDraft)> {
    let CalendarDropArea::Timed { start, end } = target.area else {
        return None;
    };
    if local_date(start, zone) != origin.date {
        return None;
    }
    let old_start = origin.event.start.instant?;
    let old_end = origin.event.end.instant?;
    let length = old_end - old_start;
    if length <= Duration::zero() {
        return None;
    }
    let (edge, press_y) = origin.resize?;
    let delta = f64::from(pointer.y - press_y) / CalendarGridLayout::POINTS_PER_MINUTE;
    if !delta.is_finite() {
        return None;
    }
    let steps = (delta / 15.0).round() as i64;
    let signed_delta = Duration::try_minutes(steps.checked_mul(15)?)?;
    let length_delta = match edge {
        CalendarResizeEdge::Start => -signed_delta,
        CalendarResizeEdge::End => signed_delta,
    };
    let new_length = length
        .checked_add(&length_delta)?
        .max(length.min(Duration::minutes(5)));
    let (new_start, new_end) = match edge {
        CalendarResizeEdge::Start => (old_end.checked_sub_signed(new_length)?, old_end),
        CalendarResizeEdge::End => (old_start, old_start.checked_add_signed(new_length)?),
    };
    if match edge {
        CalendarResizeEdge::Start => new_start < start || new_start >= end,
        CalendarResizeEdge::End => new_end > end || new_end <= start,
    } {
        return None;
    }
    let draft = |original: &crate::domain::EventTime, new_time: DateTime<chrono::FixedOffset>| {
        let old_time = original.instant?;
        let time_zone = original.time_zone_id.clone();
        let instant = if new_time == old_time {
            old_time
        } else {
            time_zone
                .as_deref()
                .and_then(|id| id.parse::<Tz>().ok())
                .map_or_else(
                    || new_time.with_timezone(old_time.offset()),
                    |zone| new_time.with_timezone(&zone).fixed_offset(),
                )
        };
        Some(EventTimeDraft::Timed { instant, time_zone })
    };
    Some((
        draft(&origin.event.start, new_start)?,
        draft(&origin.event.end, new_end)?,
    ))
}

fn paint_calendar_drop(
    ui: &egui::Ui,
    target: CalendarDrop,
    start: &EventTimeDraft,
    end: &EventTimeDraft,
    environment: ProductUiEnvironment,
    resize_edge: Option<CalendarResizeEdge>,
) {
    let palette = environment.palette;
    let painter = ui.painter().with_clip_rect(target.visible);
    let (rect, label) = match (target.area, start, end) {
        (
            CalendarDropArea::Timed {
                start: day_start, ..
            },
            EventTimeDraft::Timed { instant: start, .. },
            EventTimeDraft::Timed { instant: end, .. },
        ) => {
            let position = |at: DateTime<chrono::FixedOffset>| {
                (at.with_timezone(&Utc) - day_start).num_milliseconds() as f32 / 60_000.0
                    * CalendarGridLayout::POINTS_PER_MINUTE as f32
            };
            let y = target.bounds.top() + position(*start);
            let rect = egui::Rect::from_min_max(
                egui::pos2(target.bounds.left() + 3.0, y),
                egui::pos2(
                    target.bounds.right() - 3.0,
                    target.bounds.top() + position(*end),
                ),
            )
            .intersect(target.visible);
            let label = match resize_edge {
                Some(CalendarResizeEdge::Start) => format!(
                    "С {}",
                    start.with_timezone(&environment.time_zone).format("%H:%M")
                ),
                Some(CalendarResizeEdge::End) => format!(
                    "До {}",
                    end.with_timezone(&environment.time_zone).format("%H:%M")
                ),
                None => format!(
                    "Перенести на {}",
                    start.with_timezone(&environment.time_zone).format("%H:%M")
                ),
            };
            (rect, label)
        }
        (CalendarDropArea::Date { .. }, _, _) => (target.bounds.shrink(2.0), String::new()),
        _ => return,
    };
    if rect.is_positive() {
        painter.rect(
            rect,
            6.0,
            palette.accent.gamma_multiply(0.20),
            egui::Stroke::new(1.5, palette.accent),
            egui::StrokeKind::Inside,
        );
        if !label.is_empty() && rect.height() >= 16.0 {
            painter.text(
                rect.left_top() + egui::vec2(6.0, 3.0),
                egui::Align2::LEFT_TOP,
                label,
                ui_font(crate::ui_typography::TextRole::Tiny),
                palette.text_primary,
            );
        }
    }
}

fn timed_calendar_draft_slot(
    y: f32,
    interval: &crate::calendar_policy::CalendarDayInterval,
    time_zone: Tz,
) -> Option<CalendarDraftSlot> {
    if y < 0.0 || !y.is_finite() {
        return None;
    }
    // The grid's vertical axis uses elapsed minutes from this civil day's
    // actual start, so both sides of a daylight-saving transition stay aligned.
    let minutes = (f64::from(y) / CalendarGridLayout::POINTS_PER_MINUTE + 0.001).floor() as i64;
    let instant = interval
        .start
        .checked_add_signed(Duration::try_minutes(minutes)?)?;
    if instant >= interval.end_exclusive {
        return None;
    }
    let local = instant.with_timezone(&time_zone);
    let rounded = instant.checked_sub_signed(
        Duration::minutes(i64::from(local.minute() % 15))
            + Duration::seconds(i64::from(local.second())),
    )?;
    Some(CalendarDraftSlot::Timed(rounded.max(interval.start)))
}

fn month_caption(active: DateOnly) -> String {
    const MONTHS: [&str; 12] = [
        "Январь",
        "Февраль",
        "Март",
        "Апрель",
        "Май",
        "Июнь",
        "Июль",
        "Август",
        "Сентябрь",
        "Октябрь",
        "Ноябрь",
        "Декабрь",
    ];
    format!("{} {}", MONTHS[active.month() as usize - 1], active.year())
}

fn abbreviated_month(month: u32) -> &'static str {
    const MONTHS: [&str; 12] = [
        "янв.", "фев.", "мар.", "апр.", "май", "июн.", "июл.", "авг.", "сен.", "окт.", "ноя.",
        "дек.",
    ];
    MONTHS[month as usize - 1]
}

fn calendar_period_title(
    range: &CalendarDateRange,
    mode: CalendarPresentationMode,
    now: DateTime<Utc>,
) -> String {
    let start = range.start.with_timezone(&range.time_zone);
    let end = (range.end_exclusive - Duration::seconds(1)).with_timezone(&range.time_zone);
    if mode == CalendarPresentationMode::Week
        && (start.year(), start.month()) == (end.year(), end.month())
    {
        let year = if start.year() == now.with_timezone(&range.time_zone).year() {
            String::new()
        } else {
            format!(" {}", start.year())
        };
        return format!(
            "{}–{} {}{year}",
            start.day(),
            end.day(),
            russian_month(start.month())
        );
    }
    range_caption(range, mode)
}

fn calendar_undated_header(
    ui: &mut egui::Ui,
    palette: UiPalette,
    count: usize,
    open: bool,
    id: egui::Id,
) -> egui::Response {
    use crate::ui_icons::{Icon, paint_icon};
    use crate::ui_typography::{TextRole, font};

    let (row, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::hover());
    let response = ui
        .interact(row, id.with("header"), egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let surface = if response.hovered() || response.has_focus() {
        color_over(palette.task, palette.surface, 0.1)
    } else {
        color_over(palette.task, palette.surface, 0.045)
    };
    ui.painter().rect(
        row,
        8.0,
        surface,
        egui::Stroke::new(1.0, palette.divider),
        egui::StrokeKind::Inside,
    );
    paint_icon(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(row.left() + 16.0, row.center().y),
            egui::vec2(13.0, 13.0),
        ),
        Icon::Tasks,
        palette.task,
    );
    ui.painter().text(
        egui::pos2(row.left() + 30.0, row.center().y),
        egui::Align2::LEFT_CENTER,
        "Без срока",
        font(TextRole::Emphasis),
        palette.text_primary,
    );
    ui.painter().text(
        egui::pos2(row.right() - 34.0, row.center().y),
        egui::Align2::RIGHT_CENTER,
        count.to_string(),
        font(TextRole::Meta),
        palette.task,
    );
    paint_icon(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(row.right() - 16.0, row.center().y),
            egui::vec2(13.0, 13.0),
        ),
        if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        },
        palette.text_secondary,
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::Button,
            true,
            open,
            format!("Задачи без срока: {count}"),
        )
    });
    response
}

fn calendar_luminance(color: Color32) -> f32 {
    let srgb_to_linear = |channel: u8| {
        let value = f32::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    srgb_to_linear(color.r()) * 0.2126
        + srgb_to_linear(color.g()) * 0.7152
        + srgb_to_linear(color.b()) * 0.0722
}

fn calendar_contrast(foreground: Color32, background: Color32) -> f32 {
    let foreground = calendar_luminance(foreground);
    let background = calendar_luminance(background);
    (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05)
}

fn calendar_solid_ink(fill: Color32) -> Color32 {
    let dark = Color32::from_rgb(20, 27, 38);
    if calendar_contrast(dark, fill) >= 4.5 {
        dark
    } else if calendar_contrast(Color32::WHITE, fill) >= 4.5 {
        Color32::WHITE
    } else {
        Color32::BLACK
    }
}

fn calendar_line(
    painter: &egui::Painter,
    rect: egui::Rect,
    text: &str,
    font: egui::FontId,
    ink: Color32,
    strike: bool,
) {
    if rect.width() <= 0.0 {
        return;
    }
    let mut format = egui::TextFormat::simple(font, ink);
    if strike {
        format.strikethrough = egui::Stroke::new(1.0, ink);
    }
    let mut label = egui::text::LayoutJob::simple_format(text.to_owned(), format);
    label.wrap.max_width = rect.width();
    label.wrap.max_rows = 1;
    label.wrap.break_anywhere = true;
    let painter = painter.with_clip_rect(rect);
    let label = painter.layout_job(label);
    let origin = egui::pos2(rect.left(), rect.center().y - label.size().y / 2.0);
    painter.galley(origin, label, ink);
}

fn calendar_event_chip(
    ui: &mut egui::Ui,
    event: &CalendarEvent,
    calendar: Option<&CalendarInfo>,
    environment: ProductUiEnvironment,
    can_edit: bool,
    height: f32,
) -> egui::Response {
    use crate::ui_icons::{Icon, paint_icon};
    use crate::ui_typography::{TextRole, font};

    let palette = environment.palette;
    let writable = can_edit && !event.recurring && calendar.is_some_and(CalendarInfo::is_writable);
    let time = event_time_label(event, environment.time_zone);
    let detail = format!(
        "{} · {time} · {}",
        event.title,
        if writable {
            "Редактировать"
        } else {
            "Только просмотр"
        },
    );
    let (row, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    );
    let response = ui.interact(
        row.intersect(ui.clip_rect()),
        ui.make_persistent_id(("calendar-event-chip", event.identity())),
        if writable {
            egui::Sense::click_and_drag()
        } else {
            egui::Sense::click()
        },
    );
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let accent = google_event_color(event)
        .or_else(|| calendar_source_color(calendar))
        .unwrap_or(palette.accent);
    let opacity = if response.hovered() || response.has_focus() {
        0.25
    } else {
        0.13
    };
    let fill = color_over(accent, palette.surface, opacity);
    let ink = if calendar_contrast(palette.text_primary, fill) >= 4.5 {
        palette.text_primary
    } else {
        calendar_solid_ink(fill)
    };
    let painter = ui.painter().with_clip_rect(row);
    painter.rect_filled(row, 5.0, fill);
    painter.circle_filled(egui::pos2(row.left() + 8.0, row.center().y), 2.5, accent);
    let lock = !writable && row.width() >= 105.0;
    let label = if event.is_all_day() {
        event.title.clone()
    } else {
        format!("{time}  {}", event.title)
    };
    calendar_line(
        &painter,
        egui::Rect::from_min_max(
            row.min + egui::vec2(15.0, 0.0),
            row.max - egui::vec2(if lock { 17.0 } else { 4.0 }, 0.0),
        ),
        &label,
        font(TextRole::Tiny),
        ink,
        false,
    );
    if lock {
        paint_icon(
            &painter,
            egui::Rect::from_center_size(
                egui::pos2(row.right() - 8.0, row.center().y),
                egui::vec2(10.0, 10.0),
            ),
            Icon::Lock,
            ink,
        );
    }
    if response.has_focus() {
        painter.rect_stroke(
            row,
            5.0,
            egui::Stroke::new(1.0, palette.accent),
            egui::StrokeKind::Inside,
        );
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &detail));
    response
}

fn calendar_date_task(
    ui: &mut egui::Ui,
    task: &GoogleTask,
    favorite: bool,
    environment: ProductUiEnvironment,
    intents: &mut Vec<ProductIntent>,
) {
    use crate::ui_icons::{Icon, paint_icon};
    use crate::ui_typography::{TextRole, font};

    let palette = environment.palette;
    let identity = task.selection_identity();
    let (row, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 21.0), egui::Sense::hover());
    let state_text = if task.completed {
        "Выполнена"
    } else {
        "Не выполнена"
    };
    let painter = ui.painter().with_clip_rect(row);
    let completion = egui::Rect::from_min_max(row.min, egui::pos2(row.left() + 19.0, row.bottom()));
    let star = egui::Rect::from_min_max(egui::pos2(row.right() - 18.0, row.top()), row.max);
    let open_rect = if environment.external_services_enabled {
        egui::Rect::from_min_max(
            egui::pos2(completion.right(), row.top()),
            egui::pos2(star.left(), row.bottom()),
        )
    } else {
        row
    };
    let open = ui
        .interact(
            open_rect,
            ui.make_persistent_id(("calendar-date-task", &identity)),
            egui::Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    open.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            true,
            format!("{} · {state_text}", task.title),
        )
    });
    if open.clicked() {
        intents.push(ProductIntent::OpenTask(identity.clone()));
    }
    if ui.rect_contains_pointer(row) || open.has_focus() {
        painter.rect_filled(row, 5.0, color_over(palette.task, palette.surface, 0.11));
    }
    if open.has_focus() {
        painter.rect_stroke(
            open_rect,
            5.0,
            egui::Stroke::new(1.0, palette.accent),
            egui::StrokeKind::Inside,
        );
    }
    calendar_task_marker(&painter, completion.center(), palette, task.completed);
    if environment.external_services_enabled {
        let complete = ui
            .interact(
                completion,
                ui.make_persistent_id(("calendar-date-complete", &identity)),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        complete.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::Role::CheckBox,
                true,
                task.completed,
                format!("Отметить задачу: {}", task.title),
            )
        });
        if complete.has_focus() {
            painter.rect_stroke(
                completion,
                5.0,
                egui::Stroke::new(1.0, palette.accent),
                egui::StrokeKind::Inside,
            );
        }
        if complete.clicked() {
            intents.push(ProductIntent::SetTaskCompleted {
                identity: identity.clone(),
                completed: !task.completed,
            });
        }
        let star_action = ui
            .interact(
                star,
                ui.make_persistent_id(("calendar-date-favorite", &identity)),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Избранное");
        star_action.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, favorite, "Избранное")
        });
        if star_action.has_focus() || ui.rect_contains_pointer(row) || favorite {
            paint_icon(
                &painter,
                egui::Rect::from_center_size(star.center(), egui::vec2(12.0, 12.0)),
                if favorite {
                    Icon::StarFilled
                } else {
                    Icon::Star
                },
                palette.text_secondary,
            );
        }
        if star_action.clicked() {
            intents.push(ProductIntent::SetTaskFavorite {
                identity,
                favorite: !favorite,
            });
        }
    }
    calendar_line(
        &painter,
        egui::Rect::from_min_max(
            egui::pos2(completion.right() + 1.0, row.top()),
            egui::pos2(
                if environment.external_services_enabled {
                    star.left() - 1.0
                } else {
                    row.right() - 4.0
                },
                row.bottom(),
            ),
        ),
        &task.title,
        font(TextRole::Tiny),
        if task.completed {
            palette.text_secondary
        } else {
            palette.text_primary
        },
        task.completed,
    );
}

fn calendar_task_marker(
    painter: &egui::Painter,
    center: egui::Pos2,
    palette: UiPalette,
    completed: bool,
) {
    use crate::ui_icons::{Icon, paint_icon};

    if completed {
        painter.circle_filled(center, 5.5, palette.task);
        paint_icon(
            painter,
            egui::Rect::from_center_size(center, egui::vec2(9.0, 9.0)),
            Icon::Check,
            calendar_solid_ink(palette.task),
        );
    } else {
        painter.circle_stroke(center, 5.1, egui::Stroke::new(1.2, palette.task));
    }
}

const MONTH_MIN_ROW_HEIGHT: f32 = 62.0;
const MONTH_DATE_HEIGHT: f32 = 22.0;
const MONTH_ENTRY_HEIGHT: f32 = 18.0;

fn month_entries_budget(inner_height: f32, total_entries: usize) -> usize {
    let slots = ((inner_height - MONTH_DATE_HEIGHT) / (MONTH_ENTRY_HEIGHT + 2.0)) as usize;
    if total_entries <= 3 && total_entries <= slots {
        total_entries
    } else {
        // The last line leads to the full day rather than hiding clipped entries.
        slots.saturating_sub(1).min(3)
    }
}

fn month_date_button(
    ui: &mut egui::Ui,
    date: DateOnly,
    in_month: bool,
    is_today: bool,
    palette: UiPalette,
) -> egui::Response {
    use crate::ui_typography::{TextRole, font};

    let (row, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), MONTH_DATE_HEIGHT),
        egui::Sense::click(),
    );
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(
            row,
            6.0,
            color_over(palette.selection, palette.surface, 0.62),
        );
    }
    let name = if in_month {
        date.day().to_string()
    } else {
        format!("{} {}", date.day(), abbreviated_month(date.month()))
    };
    if is_today {
        let center = egui::pos2(row.left() + 13.0, row.center().y);
        ui.painter().circle_filled(center, 10.5, palette.accent);
        ui.painter().text(
            center,
            egui::Align2::CENTER_CENTER,
            name,
            font(TextRole::Emphasis),
            calendar_solid_ink(palette.accent),
        );
    } else {
        calendar_line(
            ui.painter(),
            egui::Rect::from_min_max(row.min + egui::vec2(4.0, 0.0), row.max),
            &name,
            font(TextRole::Emphasis),
            if in_month {
                palette.text_primary
            } else {
                palette.text_secondary
            },
            false,
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            true,
            format!(
                "{}Открыть день: {date}",
                if is_today { "Сегодня, " } else { "" }
            ),
        )
    });
    response
}

fn month_task_button(ui: &mut egui::Ui, task: &GoogleTask, palette: UiPalette) -> egui::Response {
    use crate::ui_typography::{TextRole, font};

    let (row, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), MONTH_ENTRY_HEIGHT),
        egui::Sense::click(),
    );
    let painter = ui.painter().with_clip_rect(row);
    if response.hovered() || response.has_focus() {
        painter.rect_filled(row, 5.0, color_over(palette.task, palette.surface, 0.10));
    }
    if response.has_focus() {
        painter.rect_stroke(
            row,
            5.0,
            egui::Stroke::new(1.0, palette.accent),
            egui::StrokeKind::Inside,
        );
    }
    calendar_task_marker(
        &painter,
        egui::pos2(row.left() + 9.0, row.center().y),
        palette,
        task.completed,
    );
    calendar_line(
        &painter,
        egui::Rect::from_min_max(row.min + egui::vec2(19.0, 0.0), row.max),
        &task.title,
        font(TextRole::Tiny),
        if task.completed {
            palette.text_secondary
        } else {
            palette.text_primary
        },
        task.completed,
    );
    let detail = format!(
        "Задача: {} · {}",
        task.title,
        if task.completed {
            "Выполнена"
        } else {
            "Не выполнена"
        }
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &detail));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn month_overflow_button(
    ui: &mut egui::Ui,
    hidden: usize,
    date: DateOnly,
    palette: UiPalette,
) -> egui::Response {
    use crate::ui_typography::{TextRole, font};

    let (row, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), MONTH_ENTRY_HEIGHT),
        egui::Sense::click(),
    );
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(row, 5.0, palette.selection);
    }
    calendar_line(
        ui.painter(),
        egui::Rect::from_min_max(row.min + egui::vec2(4.0, 0.0), row.max),
        &format!("Ещё {hidden}"),
        font(TextRole::Tiny),
        palette.accent,
        false,
    );
    let help = format!("Ещё {hidden} записей, открыть {date}");
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &help));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
fn calendar_test_context() -> egui::Context {
    let context = egui::Context::default();
    crate::ui_typography::install(&context);
    context
}

#[cfg(test)]
mod calendar_slot_tests {
    use super::*;

    fn environment() -> ProductUiEnvironment {
        ProductUiEnvironment {
            now: DateTime::parse_from_rfc3339("2026-12-09T08:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
            time_zone: chrono_tz::Europe::Moscow,
            first_weekday: 2,
            appearance: AppearancePreference::Light,
            calendar_week_start: CalendarWeekStart::Monday,
            palette: UiPalette::for_theme(egui::Theme::Light),
            external_services_enabled: true,
        }
    }

    fn snapshot(role: &str) -> WorkspaceSnapshot {
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.calendars.push(CalendarInfo {
            id: "fixture".into(),
            title: "Тестовый календарь".into(),
            access_role: role.into(),
            time_zone_id: Some("Pacific/Honolulu".into()),
            color_hex: Some("#128FA8".into()),
            default_reminders: None,
        });
        snapshot
    }

    fn frame(
        context: &egui::Context,
        state: &mut ProductUiState,
        snapshot: &WorkspaceSnapshot,
        events: Vec<egui::Event>,
    ) -> (egui::FullOutput, Vec<ProductIntent>) {
        frame_at_width(context, state, snapshot, 920.0, events)
    }

    fn frame_at_width(
        context: &egui::Context,
        state: &mut ProductUiState,
        snapshot: &WorkspaceSnapshot,
        width: f32,
        events: Vec<egui::Event>,
    ) -> (egui::FullOutput, Vec<ProductIntent>) {
        let mut intents = Vec::new();
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 680.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                state.show_calendar(
                    ui,
                    snapshot,
                    environment(),
                    WorkspaceUiStatus::Ready,
                    &mut intents,
                )
            },
        );
        output.textures_delta.clear();
        (output, intents)
    }

    fn press(point: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn visible_text(output: &egui::FullOutput, label: &str) -> egui::Rect {
        output
            .shapes
            .iter()
            .find_map(|entry| match &entry.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    let area = egui::Rect::from_min_size(text.pos, text.galley.size());
                    entry.clip_rect.contains(area.center()).then_some(area)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing visible label {label}"))
    }

    fn wheel(
        delta: egui::Vec2,
        phase: egui::TouchPhase,
        source: egui::MouseWheelSource,
    ) -> egui::Event {
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta,
            phase,
            source,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn day_and_week_paint_each_calendar_color_on_the_same_events() {
        let context = calendar_test_context();
        let mut state = ProductUiState::default();
        let mut snapshot = snapshot("owner");
        snapshot.calendars.push(CalendarInfo {
            id: "another".into(),
            title: "Второй календарь".into(),
            // Legacy and Google colors can differ in prefix/case.
            color_hex: Some("D85140".into()),
            ..snapshot.calendars[0].clone()
        });
        for (index, (id, title)) in [("fixture", "Первый цвет"), ("another", "Второй цвет")]
            .into_iter()
            .enumerate()
        {
            let hour = 7 + index;
            snapshot.events.push(
                CalendarEvent::decode_api(
                    &serde_json::json!({
                        "id": "same-event-id-in-different-calendars",
                        "summary": title,
                        "start": {"dateTime": format!("2026-12-09T{hour:02}:00:00Z")},
                        "end": {"dateTime": format!("2026-12-09T{hour:02}:45:00Z")}
                    }),
                    id,
                )
                .unwrap(),
            );
        }

        for mode in [
            CalendarPresentationMode::Week,
            CalendarPresentationMode::Day,
        ] {
            state.set_calendar_mode(mode);
            frame(&context, &mut state, &snapshot, vec![]);
            let (output, intents) = frame(&context, &mut state, &snapshot, vec![]);
            assert!(intents.is_empty());
            for (title, color) in [
                ("Первый цвет", Color32::from_rgb(0x12, 0x8f, 0xa8)),
                ("Второй цвет", Color32::from_rgb(0xd8, 0x51, 0x40)),
            ] {
                let center = visible_text(&output, title).center();
                assert!(
                    output.shapes.iter().any(|entry| {
                        entry.clip_rect.contains(center)
                            && matches!(&entry.shape, egui::Shape::Rect(rect)
                                if rect.rect.contains(center) && rect.fill == color)
                    }),
                    "{mode:?} must paint the source-calendar fill behind {title}"
                );
            }
        }
    }

    #[test]
    fn day_and_week_paint_distinct_event_overrides_within_one_calendar() {
        let context = calendar_test_context();
        let mut state = ProductUiState::default();
        let mut snapshot = snapshot("owner");
        let cases = [
            ("Лавандовый", Some("1"), Color32::from_rgb(0xa4, 0xbd, 0xfc)),
            ("Красный", Some("11"), Color32::from_rgb(0xdc, 0x21, 0x27)),
            ("Цвет источника", None, Color32::from_rgb(0x12, 0x8f, 0xa8)),
            (
                "Незнакомый цвет",
                Some("99"),
                Color32::from_rgb(0x12, 0x8f, 0xa8),
            ),
        ];
        for (index, (title, color, _)) in cases.iter().enumerate() {
            let hour = 7 + index;
            snapshot.events.push(
                CalendarEvent::decode_api(
                    &serde_json::json!({
                        "id": format!("override-{index}"),
                        "summary": title,
                        "colorId": color,
                        "start": {"dateTime": format!("2026-12-09T{hour:02}:00:00Z")},
                        "end": {"dateTime": format!("2026-12-09T{hour:02}:45:00Z")}
                    }),
                    "fixture",
                )
                .unwrap(),
            );
        }

        for mode in [
            CalendarPresentationMode::Week,
            CalendarPresentationMode::Day,
        ] {
            state.set_calendar_mode(mode);
            frame(&context, &mut state, &snapshot, vec![]);
            let (output, intents) = frame(&context, &mut state, &snapshot, vec![]);
            assert!(intents.is_empty());
            for (title, _, color) in cases {
                let center = visible_text(&output, title).center();
                assert!(
                    output.shapes.iter().any(|entry| {
                        entry.clip_rect.contains(center)
                            && matches!(&entry.shape, egui::Shape::Rect(rect)
                                if rect.rect.contains(center) && rect.fill == color)
                    }),
                    "{mode:?} must paint the correct event fill behind {title}"
                );
            }
        }
    }

    #[test]
    fn week_undated_strip_has_even_gaps_between_controls_and_weekday() {
        let context = calendar_test_context();
        let mut state = ProductUiState::default();
        let mut snapshot = snapshot("owner");
        snapshot.tasks.push(
            GoogleTask::decode_api(
                &serde_json::json!({"id": "undated", "title": "Без даты"}),
                "list",
            )
            .unwrap(),
        );
        frame(&context, &mut state, &snapshot, vec![]);
        let (output, _) = frame(&context, &mut state, &snapshot, vec![]);
        let today = visible_text(&output, "Сегодня").center();
        let undated = visible_text(&output, "Без срока").center();
        let rendered_rect = |center, matches_size: fn(egui::Vec2) -> bool| {
            output
                .shapes
                .iter()
                .find_map(|entry| match &entry.shape {
                    egui::Shape::Rect(rect)
                        if rect.rect.contains(center) && matches_size(rect.rect.size()) =>
                    {
                        Some(rect.rect)
                    }
                    _ => None,
                })
                .expect("visible control background")
        };
        let toolbar = rendered_rect(today, |size| {
            (72.0..=125.0).contains(&size.x) && (28.0..=36.0).contains(&size.y)
        });
        let strip = rendered_rect(undated, |size| {
            size.x > 500.0 && (31.0..=33.0).contains(&size.y)
        });
        let previous_gap = strip.top() - toolbar.bottom();
        let next_gap = visible_text(&output, "СР").top() - strip.bottom();
        assert!(
            previous_gap > 8.0 && next_gap > 8.0 && (previous_gap - next_gap).abs() <= 2.0,
            "gaps around undated: {previous_gap} then {next_gap}"
        );
    }

    #[test]
    fn timed_resize_handles_preserve_opposite_edge_and_emit_only_on_release() {
        for mode in [
            CalendarPresentationMode::Day,
            CalendarPresentationMode::Week,
        ] {
            for edge in [CalendarResizeEdge::Start, CalendarResizeEdge::End] {
                for scenario in [
                    "grow",
                    "grow-short",
                    "minimum",
                    "return",
                    "escape",
                    "outside",
                    "reader",
                    "recurring",
                ] {
                    let context = calendar_test_context();
                    let mut state = ProductUiState {
                        calendar_mode: mode,
                        ..ProductUiState::default()
                    };
                    let mut snapshot = snapshot(if scenario == "reader" {
                        "reader"
                    } else {
                        "owner"
                    });
                    let old_end = if matches!(scenario, "return" | "grow-short") {
                        "10:04:00"
                    } else {
                        "11:00:00"
                    };
                    let mut payload = serde_json::json!({
                        "id": "resize-timed", "summary": "Длительность",
                        "start": {"dateTime": "2026-12-09T10:00:00+03:00", "timeZone": "Europe/Moscow"},
                        "end": {"dateTime": format!("2026-12-09T{old_end}+03:00"), "timeZone": "Europe/Moscow"}
                    });
                    if scenario == "recurring" {
                        payload["recurringEventId"] = serde_json::json!("series");
                    }
                    let event = CalendarEvent::decode_api(&payload, "fixture").unwrap();
                    snapshot.events = vec![event.clone()];
                    frame(&context, &mut state, &snapshot, vec![]);
                    let (output, _) = frame(&context, &mut state, &snapshot, vec![]);
                    let color = Color32::from_rgb(0x12, 0x8f, 0xa8);
                    let card = output
                        .shapes
                        .iter()
                        .find_map(|entry| match &entry.shape {
                            egui::Shape::Rect(rect)
                                if rect.fill == color
                                    && entry.clip_rect.contains(rect.rect.center()) =>
                            {
                                Some(rect.rect)
                            }
                            _ => None,
                        })
                        .expect("visible timed event");
                    let point = egui::pos2(
                        card.center().x,
                        match edge {
                            CalendarResizeEdge::Start => card.top() + 3.0,
                            CalendarResizeEdge::End => card.bottom() - 3.0,
                        },
                    );
                    let direction = if edge == CalendarResizeEdge::Start {
                        -1.0
                    } else {
                        1.0
                    };
                    let target = point
                        + egui::vec2(
                            0.0,
                            direction * if scenario == "minimum" { -48.0 } else { 12.0 },
                        );
                    let (hovered, _) = frame(
                        &context,
                        &mut state,
                        &snapshot,
                        vec![egui::Event::PointerMoved(point)],
                    );
                    if scenario != "reader" && scenario != "recurring" {
                        assert_eq!(
                            hovered.platform_output.cursor_icon,
                            egui::CursorIcon::ResizeVertical,
                            "{mode:?} {edge:?} {scenario}"
                        );
                    }
                    let (_, intents) =
                        frame(&context, &mut state, &snapshot, vec![press(point, true)]);
                    assert!(intents.is_empty());
                    let (_, intents) = frame(
                        &context,
                        &mut state,
                        &snapshot,
                        vec![egui::Event::PointerMoved(target)],
                    );
                    assert!(intents.is_empty());
                    let release = match scenario {
                        "return" => {
                            frame(
                                &context,
                                &mut state,
                                &snapshot,
                                vec![egui::Event::PointerMoved(point)],
                            );
                            point
                        }
                        "escape" => {
                            frame(
                                &context,
                                &mut state,
                                &snapshot,
                                vec![egui::Event::Key {
                                    key: egui::Key::Escape,
                                    physical_key: None,
                                    pressed: true,
                                    repeat: false,
                                    modifiers: egui::Modifiers::NONE,
                                }],
                            );
                            target
                        }
                        "outside" => egui::pos2(-10.0, -10.0),
                        _ => target,
                    };
                    let (_, intents) = frame(
                        &context,
                        &mut state,
                        &snapshot,
                        vec![egui::Event::PointerMoved(release), press(release, false)],
                    );
                    if matches!(scenario, "grow" | "grow-short" | "minimum") {
                        let (new_start, new_end) = match (edge, scenario) {
                            (CalendarResizeEdge::Start, "minimum") => ("10:55:00", old_end),
                            (CalendarResizeEdge::Start, _) => ("09:45:00", old_end),
                            (CalendarResizeEdge::End, "minimum") => ("10:00:00", "10:05:00"),
                            (CalendarResizeEdge::End, "grow-short") => ("10:00:00", "10:19:00"),
                            (CalendarResizeEdge::End, _) => ("10:00:00", "11:15:00"),
                        };
                        let draft = |time| EventTimeDraft::Timed {
                            instant: DateTime::parse_from_rfc3339(&format!(
                                "2026-12-09T{time}+03:00"
                            ))
                            .unwrap(),
                            time_zone: Some("Europe/Moscow".into()),
                        };
                        assert_eq!(
                            intents,
                            vec![ProductIntent::ResizeCalendarEvent {
                                edge,
                                identity: event.identity(),
                                start: draft(new_start),
                                end: draft(new_end),
                            }],
                            "{mode:?} {edge:?} {scenario}"
                        );
                    } else {
                        assert!(
                            intents.is_empty(),
                            "{mode:?} {edge:?} {scenario}: {intents:?}"
                        );
                    }
                    assert!(state.event_editor.is_none());
                }
            }
        }
    }

    #[test]
    fn primary_drag_releases_one_timed_move_and_preserves_duration_and_grab() {
        for mode in [
            CalendarPresentationMode::Day,
            CalendarPresentationMode::Week,
        ] {
            let context = calendar_test_context();
            let mut state = ProductUiState {
                calendar_mode: mode,
                ..ProductUiState::default()
            };
            let mut snapshot = snapshot("owner");
            let event = CalendarEvent::decode_api(
                &serde_json::json!({
                    "id": "dragged-timed", "summary": "Переместить",
                    "start": {"dateTime": "2026-12-09T10:00:00+03:00", "timeZone": "Europe/Moscow"},
                    "end": {"dateTime": "2026-12-09T11:00:00+03:00", "timeZone": "Europe/Moscow"}
                }),
                "fixture",
            )
            .unwrap();
            snapshot.events = vec![event.clone()];
            frame(&context, &mut state, &snapshot, vec![]);
            let (output, _) = frame(&context, &mut state, &snapshot, vec![]);
            let color = Color32::from_rgb(0x12, 0x8f, 0xa8);
            let card = output
                .shapes
                .iter()
                .find_map(|entry| match &entry.shape {
                    egui::Shape::Rect(rect)
                        if rect.fill == color
                            && rect.rect.height() == 48.0
                            && entry.clip_rect.contains(rect.rect.center()) =>
                    {
                        Some(rect.rect)
                    }
                    _ => None,
                })
                .expect("visible timed event");
            let point = egui::pos2(card.center().x, card.top() + 12.0);
            let target = egui::pos2(
                if mode == CalendarPresentationMode::Week {
                    visible_text(&output, "10").center().x
                } else {
                    point.x
                },
                point.y + 40.0,
            );
            let (_, intents) = frame(
                &context,
                &mut state,
                &snapshot,
                vec![egui::Event::PointerMoved(point), press(point, true)],
            );
            assert!(intents.is_empty());
            let (dragged, intents) = frame(
                &context,
                &mut state,
                &snapshot,
                vec![egui::Event::PointerMoved(target)],
            );
            assert!(intents.is_empty());
            assert!(visible_text(&dragged, "Перенести на 10:45").height() > 0.0);
            let (_, intents) = frame(&context, &mut state, &snapshot, vec![press(target, false)]);
            let day = if mode == CalendarPresentationMode::Week {
                10
            } else {
                9
            };
            let draft = |hour| EventTimeDraft::Timed {
                instant: DateTime::parse_from_rfc3339(&format!(
                    "2026-12-{day:02}T{hour:02}:45:00+03:00"
                ))
                .unwrap(),
                time_zone: Some("Europe/Moscow".into()),
            };
            assert_eq!(
                intents,
                vec![ProductIntent::MoveCalendarEvent {
                    identity: event.identity(),
                    start: draft(10),
                    end: draft(11),
                }]
            );
            assert!(state.event_editor.is_none());
            assert!(frame(&context, &mut state, &snapshot, vec![]).1.is_empty());
        }
    }

    #[test]
    fn month_drag_moves_all_day_exclusive_bounds_and_keeps_timed_clock() {
        for all_day in [true, false] {
            let context = calendar_test_context();
            let mut state = ProductUiState {
                calendar_mode: CalendarPresentationMode::Month,
                ..ProductUiState::default()
            };
            let mut snapshot = snapshot("owner");
            let (start, end) = if all_day {
                (
                    serde_json::json!({"date":"2026-12-09"}),
                    serde_json::json!({"date":"2026-12-11"}),
                )
            } else {
                (
                    serde_json::json!({"dateTime":"2026-12-09T10:40:00+03:00","timeZone":"Europe/Moscow"}),
                    serde_json::json!({"dateTime":"2026-12-09T11:25:00+03:00","timeZone":"Europe/Moscow"}),
                )
            };
            let event = CalendarEvent::decode_api(
                &serde_json::json!({"id":"dragged","summary":"Встреча","start":start,"end":end}),
                "fixture",
            )
            .unwrap();
            snapshot.events = vec![event.clone()];
            frame(&context, &mut state, &snapshot, vec![]);
            let (output, _) = frame(&context, &mut state, &snapshot, vec![]);
            let source = visible_text(
                &output,
                if all_day {
                    "Встреча"
                } else {
                    "10:40  Встреча"
                },
            )
            .center();
            let eighth = visible_text(&output, "8").center();
            let ninth = visible_text(&output, "9").center();
            let target = egui::pos2(source.x + 2.0 * (ninth.x - eighth.x), source.y);
            frame(
                &context,
                &mut state,
                &snapshot,
                vec![egui::Event::PointerMoved(source), press(source, true)],
            );
            let (_, intents) = frame(
                &context,
                &mut state,
                &snapshot,
                vec![egui::Event::PointerMoved(target)],
            );
            assert!(intents.is_empty());
            let (_, intents) = frame(&context, &mut state, &snapshot, vec![press(target, false)]);
            let (start, end) = if all_day {
                (
                    EventTimeDraft::AllDay("2026-12-11".parse().unwrap()),
                    EventTimeDraft::AllDay("2026-12-13".parse().unwrap()),
                )
            } else {
                let draft = |clock| EventTimeDraft::Timed {
                    instant: DateTime::parse_from_rfc3339(&format!("2026-12-11T{clock}+03:00"))
                        .unwrap(),
                    time_zone: Some("Europe/Moscow".into()),
                };
                (draft("10:40:00"), draft("11:25:00"))
            };
            assert_eq!(
                intents,
                vec![ProductIntent::MoveCalendarEvent {
                    identity: event.identity(),
                    start,
                    end
                }]
            );
            assert!(state.event_editor.is_none());
        }
    }

    #[test]
    fn event_drag_never_commits_for_read_only_recurring_escape_overflow_or_wheel() {
        for scenario in ["reader", "recurring", "sync", "escape", "outside", "wheel"] {
            let context = calendar_test_context();
            let mut state = ProductUiState {
                calendar_mode: CalendarPresentationMode::Day,
                toolbar_refresh_blocked: scenario == "sync",
                ..ProductUiState::default()
            };
            let mut snapshot = snapshot(if scenario == "reader" {
                "reader"
            } else {
                "owner"
            });
            let mut payload = serde_json::json!({
                "id": "blocked-drag", "summary": "Переместить",
                "start":{"dateTime":"2026-12-09T10:00:00+03:00"},
                "end":{"dateTime":"2026-12-09T11:00:00+03:00"}
            });
            if scenario == "recurring" {
                payload["recurringEventId"] = serde_json::json!("series");
            }
            snapshot.events = vec![CalendarEvent::decode_api(&payload, "fixture").unwrap()];
            frame(&context, &mut state, &snapshot, vec![]);
            let (output, _) = frame(&context, &mut state, &snapshot, vec![]);
            let point = visible_text(&output, "Переместить").center();
            let target = if scenario == "outside" {
                egui::pos2(point.x, 3.0)
            } else {
                point + egui::vec2(0.0, 40.0)
            };
            frame(
                &context,
                &mut state,
                &snapshot,
                vec![egui::Event::PointerMoved(point), press(point, true)],
            );
            let (_, during) = frame(
                &context,
                &mut state,
                &snapshot,
                vec![egui::Event::PointerMoved(target)],
            );
            assert!(during.is_empty(), "{scenario}");
            let cancel = match scenario {
                "escape" => Some(egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: Some(egui::Key::Escape),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }),
                "wheel" => Some(wheel(
                    egui::vec2(0.0, -40.0),
                    egui::TouchPhase::Move,
                    egui::MouseWheelSource::Wheel,
                )),
                _ => None,
            };
            if let Some(cancel) = cancel {
                assert!(
                    frame(&context, &mut state, &snapshot, vec![cancel])
                        .1
                        .is_empty()
                );
            }
            let (_, result) = frame(&context, &mut state, &snapshot, vec![press(target, false)]);
            assert!(result.is_empty(), "{scenario}: {result:?}");
            assert!(state.event_editor.is_none(), "{scenario}");
        }
    }

    #[test]
    fn day_wheel_and_week_trackpad_scroll_both_ways_over_blank_and_event_slots() {
        for (mode, source) in [
            (CalendarPresentationMode::Day, egui::MouseWheelSource::Wheel),
            (
                CalendarPresentationMode::Week,
                egui::MouseWheelSource::Trackpad,
            ),
        ] {
            for occupied in [false, true] {
                let context = calendar_test_context();
                let mut state = ProductUiState {
                    calendar_mode: mode,
                    ..ProductUiState::default()
                };
                let mut snapshot = snapshot("owner");
                if occupied {
                    snapshot.events = vec![
                        CalendarEvent::decode_api(
                            &serde_json::json!({
                                "id": "scroll-fixture",
                                "summary": "Проверка прокрутки",
                                "start": {"dateTime": "2026-12-09T06:00:00Z"},
                                "end": {"dateTime": "2026-12-09T08:30:00Z"}
                            }),
                            "fixture",
                        )
                        .unwrap(),
                    ];
                }
                frame(&context, &mut state, &snapshot, vec![]);
                let (output, _) = frame(&context, &mut state, &snapshot, vec![]);
                let initial_hour = visible_text(&output, "11:00").top();
                let point = if occupied {
                    let fill = Color32::from_rgb(0x12, 0x8f, 0xa8);
                    output
                        .shapes
                        .iter()
                        .find_map(|entry| match &entry.shape {
                            egui::Shape::Rect(rect)
                                if rect.fill == fill
                                    && entry.clip_rect.contains(rect.rect.center()) =>
                            {
                                Some(rect.rect.center())
                            }
                            _ => None,
                        })
                        .expect("event card is rendered and its center is visible")
                } else {
                    egui::pos2(360.0, initial_hour)
                };
                let mut scroll = |dy| {
                    if source == egui::MouseWheelSource::Trackpad {
                        let (_, intents) = frame(
                            &context,
                            &mut state,
                            &snapshot,
                            vec![
                                egui::Event::PointerMoved(point),
                                wheel(egui::Vec2::ZERO, egui::TouchPhase::Start, source),
                            ],
                        );
                        assert!(intents.is_empty());
                    }
                    let (_, intents) = frame(
                        &context,
                        &mut state,
                        &snapshot,
                        vec![
                            egui::Event::PointerMoved(point),
                            wheel(egui::vec2(0.0, dy), egui::TouchPhase::Move, source),
                        ],
                    );
                    assert!(intents.is_empty());
                    if source == egui::MouseWheelSource::Trackpad {
                        let (_, intents) = frame(
                            &context,
                            &mut state,
                            &snapshot,
                            vec![wheel(egui::Vec2::ZERO, egui::TouchPhase::End, source)],
                        );
                        assert!(intents.is_empty());
                    }
                    for _ in 0..10 {
                        let (_, intents) = frame(&context, &mut state, &snapshot, vec![]);
                        assert!(intents.is_empty());
                    }
                    let (out, intents) = frame(&context, &mut state, &snapshot, vec![]);
                    assert!(intents.is_empty() && state.event_editor.is_none());
                    visible_text(&out, "11:00").top()
                };
                let down = scroll(-40.0);
                assert!(
                    down < initial_hour - 20.0,
                    "{mode:?}/{occupied}: expected down-scroll movement, {initial_hour} -> {down}"
                );
                let restored = scroll(40.0);
                assert!(
                    (restored - initial_hour).abs() < 4.0,
                    "{mode:?}/{occupied}: expected up-scroll movement, {down} -> {restored}"
                );
            }
        }
    }

    #[test]
    fn narrow_week_trackpad_keeps_horizontal_and_vertical_axes_independent() {
        let context = calendar_test_context();
        let mut state = ProductUiState {
            calendar_mode: CalendarPresentationMode::Week,
            ..ProductUiState::default()
        };
        let snapshot = snapshot("writer");
        let width = 490.0;
        frame_at_width(&context, &mut state, &snapshot, width, vec![]);
        let (output, _) = frame_at_width(&context, &mut state, &snapshot, width, vec![]);
        let initial_day = visible_text(&output, "9").center().x;
        let initial_hour = visible_text(&output, "11:00").top();
        let point = egui::pos2(initial_day, initial_hour + 18.0);
        let source = egui::MouseWheelSource::Trackpad;
        let mut pan = |delta| {
            for events in [
                vec![
                    egui::Event::PointerMoved(point),
                    wheel(egui::Vec2::ZERO, egui::TouchPhase::Start, source),
                ],
                vec![wheel(delta, egui::TouchPhase::Move, source)],
                vec![wheel(egui::Vec2::ZERO, egui::TouchPhase::End, source)],
            ] {
                let (_, intents) = frame_at_width(&context, &mut state, &snapshot, width, events);
                assert!(intents.is_empty() && state.event_editor.is_none());
            }
            let (out, intents) = frame_at_width(&context, &mut state, &snapshot, width, vec![]);
            assert!(intents.is_empty() && state.event_editor.is_none());
            (
                visible_text(&out, "9").center().x,
                visible_text(&out, "11:00").top(),
            )
        };
        let (left, up) = pan(egui::vec2(-55.0, -44.0));
        assert!(
            left < initial_day - 25.0,
            "day columns pan horizontally: {initial_day} -> {left}"
        );
        assert!(
            up < initial_hour - 25.0,
            "hours scroll vertically: {initial_hour} -> {up}"
        );
        let (right, down) = pan(egui::vec2(55.0, 44.0));
        assert!((right - initial_day).abs() < 4.0);
        assert!((down - initial_hour).abs() < 4.0);
    }

    #[test]
    fn empty_day_and_week_click_open_local_rounded_drafts_without_a_write_intent() {
        for (mode, number, expected) in [
            (CalendarPresentationMode::Day, "9", "2026-12-09"),
            (CalendarPresentationMode::Week, "11", "2026-12-11"),
        ] {
            let context = calendar_test_context();
            let mut state = ProductUiState {
                calendar_mode: mode,
                ..ProductUiState::default()
            };
            let snapshot = snapshot("owner");
            frame(&context, &mut state, &snapshot, vec![]);
            let (output, _) = frame(&context, &mut state, &snapshot, vec![]);
            let point = egui::pos2(
                visible_text(&output, number).center().x,
                visible_text(&output, "10:00").top() - 1.0
                    + 37.0 * CalendarGridLayout::POINTS_PER_MINUTE as f32,
            );
            frame(
                &context,
                &mut state,
                &snapshot,
                vec![egui::Event::PointerMoved(point), press(point, true)],
            );
            assert!(
                state.event_editor.is_none(),
                "mouse-down alone is not a creation action"
            );
            let (_, intents) = frame(&context, &mut state, &snapshot, vec![press(point, false)]);
            assert!(
                intents.is_empty(),
                "opening a draft must not submit changes"
            );
            let editor = state
                .event_editor
                .expect("visible empty timed slot opens editor");
            assert!(!editor.all_day);
            assert_eq!(editor.start, format!("{expected} 10:30"));
            assert_eq!(editor.end, format!("{expected} 11:30"));
            assert_eq!(
                editor.time_zone_id, "Europe/Moscow",
                "use visible grid time, not the calendar's Honolulu timezone"
            );
            assert_eq!(editor.calendar_id.as_deref(), Some("fixture"));
        }
    }

    #[test]
    fn empty_month_click_opens_a_one_day_draft_and_date_heading_still_drills_down() {
        let context = calendar_test_context();
        let mut state = ProductUiState {
            calendar_mode: CalendarPresentationMode::Month,
            ..ProductUiState::default()
        };
        let snapshot = snapshot("writer");
        frame(&context, &mut state, &snapshot, vec![]);
        let (output, _) = frame(&context, &mut state, &snapshot, vec![]);
        let heading = visible_text(&output, "1");
        let empty = heading.center() + egui::vec2(22.0, 31.0);
        frame(
            &context,
            &mut state,
            &snapshot,
            vec![egui::Event::PointerMoved(empty), press(empty, true)],
        );
        let (_, intents) = frame(&context, &mut state, &snapshot, vec![press(empty, false)]);
        assert!(intents.is_empty());
        let draft = state
            .event_editor
            .take()
            .expect("month whitespace creates a local event draft");
        assert!(draft.all_day);
        assert_eq!(draft.start, "2026-12-01");
        assert_eq!(draft.end, draft.start);
        assert_eq!(state.calendar_mode, CalendarPresentationMode::Month);

        let heading = heading.center();
        frame(
            &context,
            &mut state,
            &snapshot,
            vec![egui::Event::PointerMoved(heading), press(heading, true)],
        );
        let (_, intents) = frame(&context, &mut state, &snapshot, vec![press(heading, false)]);
        assert_eq!(
            intents,
            vec![ProductIntent::SetCalendarMode(
                CalendarPresentationMode::Day
            )]
        );
        assert!(state.event_editor.is_none());
    }

    #[test]
    fn read_only_drag_scroll_and_existing_card_do_not_open_a_new_event() {
        for (role, gesture) in [
            ("reader", "click"),
            ("owner", "drag"),
            ("owner", "scroll"),
            ("owner", "event"),
        ] {
            let context = calendar_test_context();
            let mut state = ProductUiState {
                calendar_mode: CalendarPresentationMode::Day,
                ..ProductUiState::default()
            };
            let mut snapshot = snapshot(role);
            let event = CalendarEvent::decode_api(
                &serde_json::json!({
                    "id": "existing",
                    "summary": "Ранее созданное событие",
                    "start": {"dateTime": "2026-12-09T07:00:00Z"},
                    "end": {"dateTime": "2026-12-09T08:00:00Z"}
                }),
                "fixture",
            )
            .unwrap();
            let identity = event.identity();
            snapshot.events = vec![event];
            frame(&context, &mut state, &snapshot, vec![]);
            let (output, _) = frame(&context, &mut state, &snapshot, vec![]);
            let mut point = egui::pos2(360.0, visible_text(&output, "11:00").top() + 17.0);
            if gesture == "event" {
                point = visible_text(&output, "Ранее созданное событие").center();
            }
            frame(
                &context,
                &mut state,
                &snapshot,
                vec![egui::Event::PointerMoved(point), press(point, true)],
            );
            if gesture == "drag" {
                point.y += 50.0;
                frame(
                    &context,
                    &mut state,
                    &snapshot,
                    vec![egui::Event::PointerMoved(point)],
                );
            }
            if gesture == "scroll" {
                frame(
                    &context,
                    &mut state,
                    &snapshot,
                    vec![egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, -40.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: egui::Modifiers::NONE,
                    }],
                );
            }
            let (_, intents) = frame(&context, &mut state, &snapshot, vec![press(point, false)]);
            assert!(
                state.event_editor.is_none(),
                "{role}/{gesture} must not create a draft"
            );
            assert_eq!(
                intents,
                if gesture == "event" {
                    vec![ProductIntent::OpenEvent(identity)]
                } else {
                    Vec::new()
                }
            );
        }
    }

    #[test]
    fn grid_uses_elapsed_local_day_through_dst_and_does_not_save_repeated_wall_time() {
        let zone = chrono_tz::America::New_York;
        let day =
            CalendarTimeGridLayout::day_interval(DateOnly::parse("2026-03-08").unwrap(), zone)
                .unwrap();
        let Some(CalendarDraftSlot::Timed(hit)) =
            timed_calendar_draft_slot(2.0 * 60.0 * 0.8, &day, zone)
        else {
            panic!("valid slot")
        };
        assert_eq!(
            hit.with_timezone(&zone).format("%H:%M").to_string(),
            "03:00"
        );

        let mut state = ProductUiState::default();
        let snapshot = snapshot("owner");
        let repeated = DateTime::parse_from_rfc3339("2026-11-01T06:30:00Z")
            .unwrap()
            .with_timezone(&Utc);
        state.create_event_from_slot(
            &snapshot,
            ProductUiEnvironment {
                time_zone: zone,
                ..environment()
            },
            Some(CalendarDraftSlot::Timed(repeated)),
        );
        let draft = state.event_editor.expect("repeated time displays warning");
        assert_eq!(draft.start, "2026-11-01 01:30");
        assert!(draft.error.is_some());
        assert!(
            event_form_data(
                "Проверка",
                &draft.start,
                &draft.end,
                draft.all_day,
                &draft.time_zone_id
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod month_grid_tests {
    use super::*;

    #[test]
    fn month_caption_uses_active_month_and_grid_keeps_civil_weekday_positions() {
        let november_30 = DateOnly::parse("2026-11-30").unwrap();
        let december_1 = DateOnly::parse("2026-12-01").unwrap();
        assert_eq!(month_caption(december_1), "Декабрь 2026");
        assert_eq!(month_grid_slot(november_30, december_1, 2), 1);
        assert_eq!(month_grid_slot(november_30, december_1, 1), 2);
        let december_29 = DateOnly::parse("2011-12-29").unwrap();
        let december_31 = DateOnly::parse("2011-12-31").unwrap();
        assert_eq!(month_grid_slot(december_29, december_31, 2), 5);
    }

    #[test]
    fn compact_month_shows_today_and_last_week_before_scrolling() {
        let context = calendar_test_context();
        let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let environment = ProductUiEnvironment {
            now,
            time_zone: chrono_tz::UTC,
            first_weekday: 2,
            appearance: AppearancePreference::Light,
            calendar_week_start: CalendarWeekStart::Monday,
            palette: UiPalette::for_theme(egui::Theme::Light),
            external_services_enabled: false,
        };
        let mut state = ProductUiState {
            calendar_mode: CalendarPresentationMode::Month,
            ..ProductUiState::default()
        };
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.events = (0..6)
            .map(|event| {
                CalendarEvent::decode_api(
                    &serde_json::json!({
                        "id": format!("fixture-{event}"),
                        "summary": format!("Событие {event}"),
                        "start": {"dateTime": "2026-12-22T09:00:00Z"},
                        "end": {"dateTime": "2026-12-22T10:00:00Z"}
                    }),
                    "fixture",
                )
                .unwrap()
            })
            .collect();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 680.0));
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                state.show(ui, &snapshot, environment, WorkspaceUiStatus::Demo);
            },
        );
        output.textures_delta.clear();
        let visible_text = |predicate: &dyn Fn(&str) -> bool| {
            output.shapes.iter().any(|entry| {
                matches!(&entry.shape,
                    egui::Shape::Text(text) if predicate(text.galley.text())
                        && entry.clip_rect.contains(text.pos + text.galley.size() / 2.0)
                )
            })
        };
        for day in ["22", "31", "3 янв."] {
            assert!(
                visible_text(&|label| label == day),
                "date {day} visible at 900×680"
            );
        }
        assert!(
            visible_text(&|label| label.starts_with("Ещё ")),
            "overflow remains actionable"
        );
        assert_eq!(month_entries_budget(MONTH_MIN_ROW_HEIGHT - 10.0, 5), 0);
        assert_eq!(month_entries_budget(72.0 - 10.0, 5), 1);
        assert_eq!(month_entries_budget(130.0 - 10.0, 5), 3);
    }

    #[test]
    fn narrow_full_workspace_keeps_month_visible_after_expanding_many_undated_tasks() {
        let context = calendar_test_context();
        let now = DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let environment = ProductUiEnvironment {
            now,
            time_zone: chrono_tz::UTC,
            first_weekday: 2,
            appearance: AppearancePreference::Light,
            calendar_week_start: CalendarWeekStart::Monday,
            palette: UiPalette::for_theme(egui::Theme::Light),
            external_services_enabled: false,
        };
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.tasks = (0..50)
            .map(|index| GoogleTask {
                id: index.to_string(),
                task_list_id: "fixture".into(),
                title: format!("Длинная задача без срока {index}"),
                notes: None,
                due: None,
                completed: false,
                deleted: false,
                updated: None,
                position: None,
                parent: None,
            })
            .collect();
        let mut state = ProductUiState {
            calendar_mode: CalendarPresentationMode::Month,
            ..ProductUiState::default()
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(820.0, 820.0));
        let mut time = 0.0;
        let mut run = |events| {
            time += 1.0 / 60.0;
            let mut out = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    state.show(ui, &snapshot, environment, WorkspaceUiStatus::Demo);
                },
            );
            out.textures_delta.clear();
            out
        };
        let visible_text = |output: &egui::FullOutput, label| {
            output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => {
                        let center = text.pos + text.galley.size() / 2.0;
                        clipped.clip_rect.contains(center).then_some(center)
                    }
                    _ => None,
                })
        };
        run(Vec::new());
        let output = run(Vec::new());
        let closed_header =
            visible_text(&output, "ПН").expect("month grid at 820pt before expansion");
        let button = visible_text(&output, "Без срока").expect("undated task control");
        let click = |pressed| egui::Event::PointerButton {
            pos: button,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        run(vec![egui::Event::PointerMoved(button), click(true)]);
        run(vec![click(false)]);
        for _ in 0..15 {
            run(Vec::new());
        }
        let output = run(Vec::new());
        let opened_header =
            visible_text(&output, "ПН").expect("month grid at 820pt after expansion");
        assert!(opened_header.y > closed_header.y + 30.0);
        assert!(opened_header.y < closed_header.y + 165.0);
        assert!(visible_text(&output, "Длинная задача без срока 0").is_some());
    }

    #[test]
    fn changing_from_week_to_month_uses_the_month_range_in_the_same_frame() {
        let context = calendar_test_context();
        let now = DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let environment = ProductUiEnvironment {
            now,
            time_zone: chrono_tz::UTC,
            first_weekday: 2,
            appearance: AppearancePreference::Light,
            calendar_week_start: CalendarWeekStart::Monday,
            palette: UiPalette::for_theme(egui::Theme::Light),
            external_services_enabled: false,
        };
        let snapshot = WorkspaceSnapshot::empty();
        let mut state = ProductUiState {
            calendar_mode: CalendarPresentationMode::Week,
            palette: environment.palette,
            ..ProductUiState::default()
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(820.0, 620.0));
        let mut run = |events| {
            let mut intents = Vec::new();
            let mut out = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    state.show_calendar(
                        ui,
                        &snapshot,
                        environment,
                        WorkspaceUiStatus::Demo,
                        &mut intents,
                    )
                },
            );
            out.textures_delta.clear();
            (out, intents)
        };
        run(Vec::new());
        let text_center = |output: &egui::FullOutput, label| {
            output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => {
                        Some(text.pos + text.galley.size() / 2.0)
                    }
                    _ => None,
                })
        };
        let (output, _) = run(Vec::new());
        let position = text_center(&output, "Месяц").expect("visible month mode button");
        let click = |pressed| egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        run(vec![egui::Event::PointerMoved(position), click(true)]);
        let (output, intents) = run(vec![click(false)]);
        assert_eq!(
            intents,
            vec![ProductIntent::SetCalendarMode(
                CalendarPresentationMode::Month
            )]
        );
        let cells = output
            .shapes
            .iter()
            .filter(|clipped| match &clipped.shape {
                egui::Shape::Rect(rect) => {
                    rect.stroke.color == environment.palette.divider
                        && rect.rect.height() >= MONTH_MIN_ROW_HEIGHT - 0.01
                }
                _ => false,
            })
            .count();
        assert!(
            cells >= 14,
            "month must have more than the previous week's row"
        );
        let (output, _) = run(Vec::new());
        assert!(text_center(&output, "Декабрь 2026").is_some());
    }

    #[test]
    fn narrow_month_renders_seven_aligned_days_and_can_open_the_selected_date() {
        let context = calendar_test_context();
        let now = DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let environment = ProductUiEnvironment {
            now,
            time_zone: chrono_tz::UTC,
            first_weekday: 2,
            appearance: AppearancePreference::Light,
            calendar_week_start: CalendarWeekStart::Monday,
            palette: UiPalette::for_theme(egui::Theme::Light),
            external_services_enabled: false,
        };
        let mut state = ProductUiState {
            calendar_mode: CalendarPresentationMode::Month,
            palette: environment.palette,
            ..ProductUiState::default()
        };
        let range = CalendarDatePolicy::range_containing(
            now,
            state.calendar_mode,
            environment.time_zone,
            environment.first_weekday,
        )
        .unwrap();
        let event = CalendarEvent::decode_api(
            &serde_json::json!({
                "id": "long-title",
                "summary": "Длинное название события не должно увеличивать ширину ячейки".repeat(4),
                "start": {"dateTime": "2026-12-01T09:00:00Z"},
                "end": {"dateTime": "2026-12-01T10:00:00Z"}
            }),
            "fixture",
        )
        .unwrap();
        let projection =
            CalendarWorkspaceProjection::new(&range, false, &[event], &[], None, None, "").unwrap();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 620.0));
        let mut run = |events| {
            let mut intents = Vec::new();
            let mut out = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    state.show_month(ui, environment, &projection, &[], false, &mut intents);
                },
            );
            out.textures_delta.clear();
            (out, intents)
        };
        run(Vec::new());
        let (output, _) = run(Vec::new());
        let mut cells: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(rect)
                    if rect.stroke.color == environment.palette.divider
                        && rect.rect.height() >= MONTH_MIN_ROW_HEIGHT - 0.01
                        && rect.rect.width() < 100.0 =>
                {
                    Some((rect.rect, clipped.clip_rect))
                }
                _ => None,
            })
            .collect();
        cells.sort_by(|(left, _), (right, _)| {
            left.top()
                .total_cmp(&right.top())
                .then_with(|| left.left().total_cmp(&right.left()))
        });
        let first = cells[0].0;
        let first_row: Vec<_> = cells
            .iter()
            .take_while(|(rect, _)| rect.top() == first.top())
            .collect();
        assert_eq!(first_row.len(), 7);
        assert!(first_row.windows(2).all(|pair| {
            let (left, _) = pair[0];
            let (right, clip) = pair[1];
            left.right() < right.left()
                && (left.width() - right.width()).abs() < 0.1
                && clip.contains(right.center())
        }));
        let second = first_row[1].0;
        let position = egui::pos2(second.center().x, second.top() + 16.0);
        let click = |pressed| egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        run(vec![egui::Event::PointerMoved(position), click(true)]);
        let (_, intents) = run(vec![click(false)]);
        assert_eq!(
            intents,
            vec![ProductIntent::SetCalendarMode(
                CalendarPresentationMode::Day
            )]
        );
        assert_eq!(
            local_date(state.calendar_cursor(environment), environment.time_zone).to_string(),
            "2026-12-01",
        );
    }
}

fn color_over(foreground: Color32, background: Color32, opacity: f32) -> Color32 {
    let mix =
        |f: u8, b: u8| (f32::from(f) * opacity + f32::from(b) * (1.0 - opacity)).round() as u8;
    Color32::from_rgb(
        mix(foreground.r(), background.r()),
        mix(foreground.g(), background.g()),
        mix(foreground.b(), background.b()),
    )
}

fn calendar_source_color(calendar: Option<&CalendarInfo>) -> Option<Color32> {
    let raw = calendar.and_then(|calendar| calendar.color_hex.as_deref())?;
    // Both Google (#RRGGBB) and bare legacy colors identify the same source
    // in the sidebar and every calendar view. The fill must remain opaque.
    let raw = raw.trim();
    let hex = raw.strip_prefix('#').unwrap_or(raw);
    let value = u32::from_str_radix(hex, 16).ok()?;
    match (hex.len(), hex.bytes().all(|byte| byte.is_ascii_hexdigit())) {
        (3, true) => Some(Color32::from_rgb(
            ((value >> 8) as u8 & 15) * 17,
            ((value >> 4) as u8 & 15) * 17,
            (value as u8 & 15) * 17,
        )),
        (6, true) => Some(Color32::from_rgb(
            (value >> 16) as u8,
            (value >> 8) as u8,
            value as u8,
        )),
        _ => None,
    }
}

fn google_event_color(event: &CalendarEvent) -> Option<Color32> {
    // Snapshot of the legacy Google Colors.get event backgrounds. IDs are a
    // different palette from calendar IDs; no request is needed to draw them.
    // Custom eventLabelId is a separate API, not an index into these colors.
    // https://developers.google.com/workspace/calendar/api/v3/reference/colors
    let rgb: u32 = match event.color_id.as_deref() {
        Some("1") => 0xa4bdfc,
        Some("2") => 0x7ae7bf,
        Some("3") => 0xdbadff,
        Some("4") => 0xff887c,
        Some("5") => 0xfbd75b,
        Some("6") => 0xffb878,
        Some("7") => 0x46d6db,
        Some("8") => 0xe1e1e1,
        Some("9") => 0x5484ed,
        Some("10") => 0x51b749,
        Some("11") => 0xdc2127,
        _ => return None,
    };
    Some(Color32::from_rgb(
        (rgb >> 16) as u8,
        (rgb >> 8) as u8,
        rgb as u8,
    ))
}

fn timed_event_card_rect(
    column: egui::Rect,
    placement: &CalendarTimedPlacement,
    minimum_height: f64,
) -> egui::Rect {
    let lane_width = (column.width() - 6.0).max(0.0) / placement.lane_count.max(1) as f32;
    let gap = (lane_width * 0.1).min(2.0);
    let top = column.top()
        + (placement.start_offset_minutes * CalendarGridLayout::POINTS_PER_MINUTE) as f32;
    let height =
        CalendarTimedCardLayout::display_height(placement.duration_minutes, minimum_height);
    let left = column.left() + 3.0 + lane_width * placement.lane_index as f32;
    egui::Rect::from_min_size(
        egui::pos2(left, top),
        egui::vec2(lane_width - gap, height as f32),
    )
    .intersect(column)
}

#[cfg(test)]
mod timeline_geometry_tests {
    use super::*;

    fn column(height: f32) -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(60.0, 100.0), egui::vec2(180.0, height))
    }

    fn placement(start: f64, duration: f64, lane: usize) -> CalendarTimedPlacement {
        CalendarTimedPlacement {
            identity: CalendarEventIdentity {
                calendar_id: "fixture".into(),
                event_id: format!("lane-{lane}"),
            },
            start_offset_minutes: start,
            duration_minutes: duration,
            lane_index: lane,
            lane_count: 2,
        }
    }

    #[test]
    fn solid_event_cards_choose_legible_ink_in_light_and_dark_appearances() {
        let hues = [
            Color32::from_rgb(0, 157, 214),
            Color32::from_rgb(242, 81, 31),
            Color32::from_rgb(237, 135, 120),
            Color32::from_rgb(117, 117, 117),
            Color32::from_rgb(24, 28, 33),
            Color32::from_rgb(242, 244, 249),
        ];
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let palette = UiPalette::for_theme(theme);
            for hue in hues {
                for fill in [hue, color_over(hue, palette.surface, 0.85)] {
                    assert!(calendar_contrast(calendar_solid_ink(fill), fill) >= 4.5);
                }
            }
        }
    }

    #[test]
    fn week_at_desktop_width_shows_seven_headers_and_matching_hours() {
        let context = calendar_test_context();
        let now = DateTime::parse_from_rfc3339("2026-12-22T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let environment = ProductUiEnvironment {
            now,
            time_zone: chrono_tz::UTC,
            first_weekday: 2,
            appearance: AppearancePreference::Light,
            calendar_week_start: CalendarWeekStart::Monday,
            palette: UiPalette::for_theme(egui::Theme::Light),
            external_services_enabled: false,
        };
        let state = ProductUiState {
            calendar_mode: CalendarPresentationMode::Week,
            palette: environment.palette,
            ..ProductUiState::default()
        };
        let range = CalendarDatePolicy::range_containing(
            now,
            state.calendar_mode,
            environment.time_zone,
            environment.first_weekday,
        )
        .unwrap();
        let projection =
            CalendarWorkspaceProjection::new(&range, false, &[], &[], None, None, "").unwrap();
        let render = || {
            let mut out = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(820.0, 620.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    state.show_day_or_week(ui, environment, &projection, &[], &mut Vec::new());
                },
            );
            out.textures_delta.clear();
            out
        };
        render();
        let output = render();
        for day in 21..=27 {
            assert!(
                output.shapes.iter().any(|entry| matches!(&entry.shape,
                    egui::Shape::Text(text) if text.galley.text() == day.to_string()
                        && entry.clip_rect.contains(text.pos + text.galley.size() / 2.0)
                )),
                "date {day} is visible"
            );
        }
        assert!(
            output.shapes.iter().any(|entry| matches!(&entry.shape,
                egui::Shape::Text(text) if text.galley.text() == "09:00"
            )),
            "hour marks remain in the common axis"
        );
    }

    #[test]
    fn simultaneous_timed_cards_share_an_hour_but_not_their_click_area() {
        let left = timed_event_card_rect(column(1152.0), &placement(480.0, 60.0, 0), 24.0);
        let right = timed_event_card_rect(column(1152.0), &placement(480.0, 15.0, 1), 24.0);
        assert_eq!(left.top(), 484.0);
        assert_eq!(left.top(), right.top());
        assert_eq!(left.height(), 48.0);
        assert_eq!(right.height(), 24.0);
        assert!(left.right() < right.left());
    }

    #[test]
    fn midnight_clip_matches_real_short_and_long_day_bounds() {
        for minutes in [1380.0, 1500.0] {
            let day = column(minutes * CalendarGridLayout::POINTS_PER_MINUTE as f32);
            let card =
                timed_event_card_rect(day, &placement(f64::from(minutes) - 5.0, 5.0, 0), 24.0);
            assert_eq!(card.bottom(), day.bottom());
            assert_eq!(card.height(), 4.0);
        }
    }

    #[test]
    fn actual_dst_marks_disambiguate_repeated_hours_without_moving_event_lanes() {
        let tz: Tz = "America/New_York".parse().unwrap();
        let date = DateOnly::parse("2026-11-01").unwrap();
        let day = CalendarTimeGridLayout::day_interval(date, tz).unwrap();
        let marks = CalendarTimeGridLayout::hour_marks(&day, tz);
        let repeated: Vec<_> = marks.iter().filter(|mark| mark.local_hour == 1).collect();
        assert_eq!(repeated.len(), 2);
        assert_ne!(repeated[0].label, repeated[1].label);
        let first = timed_event_card_rect(
            column(1200.0),
            &placement(repeated[0].offset_minutes, 35.0, 1),
            24.0,
        );
        let second = timed_event_card_rect(
            column(1200.0),
            &placement(repeated[1].offset_minutes, 35.0, 1),
            24.0,
        );
        assert_eq!(second.top() - first.top(), 48.0);
        assert_eq!(first.left(), second.left());
    }

    #[test]
    fn positioned_read_only_event_remains_clickable_without_emitting_a_mutation() {
        let context = calendar_test_context();
        let now = DateTime::parse_from_rfc3339("2026-12-09T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let environment = ProductUiEnvironment {
            now,
            time_zone: chrono_tz::UTC,
            first_weekday: 2,
            appearance: AppearancePreference::Light,
            calendar_week_start: CalendarWeekStart::Monday,
            palette: UiPalette::for_theme(egui::Theme::Light),
            external_services_enabled: false,
        };
        let state = ProductUiState {
            calendar_mode: CalendarPresentationMode::Day,
            palette: environment.palette,
            ..ProductUiState::default()
        };
        let event = CalendarEvent::decode_api(
            &serde_json::json!({
                "id": "test-09",
                "summary": "Открывается для просмотра",
                "start": {"dateTime": "2026-12-09T09:00:00Z"},
                "end": {"dateTime": "2026-12-09T10:00:00Z"}
            }),
            "fixture",
        )
        .unwrap();
        let identity = event.identity();
        let range = CalendarDatePolicy::range_containing(
            now,
            state.calendar_mode,
            environment.time_zone,
            environment.first_weekday,
        )
        .unwrap();
        let projection =
            CalendarWorkspaceProjection::new(&range, true, &[event], &[], None, None, "").unwrap();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 600.0));
        let run = |events| {
            let mut intents = Vec::new();
            let mut out = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    state.show_day_or_week(ui, environment, &projection, &[], &mut intents);
                },
            );
            out.textures_delta.clear();
            (out, intents)
        };
        run(Vec::new());
        let (output, _) = run(Vec::new());
        let card_color = environment.palette.accent;
        let position = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(rect)
                    if rect.fill == card_color
                        && rect.rect.height() == 48.0
                        && clipped.clip_rect.contains(rect.rect.center()) =>
                {
                    Some(rect.rect.center())
                }
                _ => None,
            })
            .expect("09:00 card is visible after the initial offset");
        let click = |pressed| egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        run(vec![egui::Event::PointerMoved(position), click(true)]);
        let (_, intents) = run(vec![click(false)]);
        assert_eq!(intents, vec![ProductIntent::OpenEvent(identity)]);
    }
}

fn show_timed_event_card(
    ui: &mut egui::Ui,
    (card, clip): (egui::Rect, egui::Rect),
    event: &CalendarEvent,
    calendar: Option<&CalendarInfo>,
    environment: ProductUiEnvironment,
    (date, identity): (DateOnly, &CalendarEventIdentity),
    (can_resize_start, can_resize_end): (bool, bool),
    intents: &mut Vec<ProductIntent>,
) -> (
    egui::Response,
    Option<egui::Response>,
    Option<egui::Response>,
) {
    use crate::ui_icons::{Icon, paint_icon};
    use crate::ui_typography::{TextRole, font};

    let palette = environment.palette;
    let writable = environment.external_services_enabled
        && !event.recurring
        && calendar.is_some_and(CalendarInfo::is_writable);
    let time = event_time_label(event, environment.time_zone);
    let end = event.end.instant.map(|instant| {
        instant
            .with_timezone(&environment.time_zone)
            .format("%H:%M")
            .to_string()
    });
    let time = end.map_or_else(|| time.clone(), |end| format!("{time}–{end}"));
    let access = if writable {
        "Редактировать"
    } else {
        "Только просмотр"
    };
    let detail = format!(
        "{} · {} · {} · {}",
        event.title,
        time,
        calendar.map_or("Неизвестный календарь", |calendar| {
            calendar.title.as_str()
        }),
        access,
    );
    let event_color = google_event_color(event);
    let source_color = calendar_source_color(calendar);
    let color_hint = if event_color.is_none() && source_color.is_some() {
        " · Цвет календаря"
    } else {
        ""
    };
    let hit_rect = card.intersect(clip);
    // Keep at least a central hit region even on visually compressed events.
    let handle_height = (card.height() / 4.0).min(6.0);
    let resize_start_rect = egui::Rect::from_min_max(
        card.left_top(),
        egui::pos2(card.right(), card.top() + handle_height),
    )
    .intersect(clip);
    let resize_end_rect = egui::Rect::from_min_max(
        egui::pos2(card.left(), card.bottom() - handle_height),
        card.right_bottom(),
    )
    .intersect(clip);
    let resize_response = |rect: egui::Rect, edge: &'static str| {
        ui.interact(
            rect,
            ui.make_persistent_id(("calendar-time-card-resize", edge, date, identity)),
            egui::Sense::drag(),
        )
        .on_hover_cursor(egui::CursorIcon::ResizeVertical)
    };
    let resize_start = (can_resize_start && writable && resize_start_rect.is_positive())
        .then(|| resize_response(resize_start_rect, "start"));
    let resize_end = (can_resize_end && writable && resize_end_rect.is_positive())
        .then(|| resize_response(resize_end_rect, "end"));
    let mut body_rect = hit_rect;
    if resize_start.is_some() {
        body_rect.min.y = body_rect
            .min
            .y
            .max(resize_start_rect.bottom())
            .min(body_rect.max.y);
    }
    if resize_end.is_some() {
        body_rect.max.y = body_rect
            .max
            .y
            .min(resize_end_rect.top())
            .max(body_rect.min.y);
    }
    let response = ui
        .interact(
            body_rect,
            ui.make_persistent_id(("calendar-time-card", date, identity)),
            if writable {
                egui::Sense::click_and_drag()
            } else {
                egui::Sense::click()
            },
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            ui.is_enabled(),
            format!("{detail}{color_hint}"),
        )
    });
    if response.clicked() {
        intents.push(ProductIntent::OpenEvent(event.identity()));
    }
    let painter = ui.painter().with_clip_rect(hit_rect);
    let accent = event_color.or(source_color).unwrap_or(palette.accent);
    let fill = if response.hovered()
        || response.has_focus()
        || [resize_start.as_ref(), resize_end.as_ref()]
            .into_iter()
            .flatten()
            .any(|r| r.hovered() || r.dragged())
    {
        color_over(accent, palette.surface, 0.85)
    } else {
        accent
    };
    let ink = calendar_solid_ink(fill);
    painter.rect_filled(card, 5.0, fill);
    for (resize, y) in [
        (resize_start.as_ref(), card.top() + handle_height / 2.0),
        (resize_end.as_ref(), card.bottom() - handle_height / 2.0),
    ] {
        if resize.is_some_and(|r| response.hovered() || r.hovered() || r.dragged()) {
            painter.line_segment(
                [
                    egui::pos2(card.center().x - 6.0, y),
                    egui::pos2(card.center().x + 6.0, y),
                ],
                egui::Stroke::new(1.0, ink),
            );
        }
    }
    if response.has_focus() {
        painter.rect_stroke(
            card,
            5.0,
            egui::Stroke::new(1.0, ink),
            egui::StrokeKind::Inside,
        );
    }
    if card.width() < 12.0 || card.height() < 13.0 {
        return (response, resize_start, resize_end);
    }
    let show_lock = !writable && card.width() >= 104.0;
    if show_lock {
        paint_icon(
            &painter,
            egui::Rect::from_center_size(
                egui::pos2(card.right() - 9.0, card.top() + 10.0),
                egui::vec2(11.0, 11.0),
            ),
            Icon::Lock,
            ink,
        );
    }
    let title_lines = if card.height() >= 47.0 { 2 } else { 1 };
    let show_time = card.height() >= 36.0 && card.width() >= 57.0;
    let mut title = egui::text::LayoutJob::simple_format(
        event.title.clone(),
        egui::TextFormat::simple(font(TextRole::Meta), ink),
    );
    title.wrap.max_width = (card.width() - if show_lock { 23.0 } else { 11.0 }).max(1.0);
    title.wrap.max_rows = title_lines;
    title.wrap.break_anywhere = true;
    let title = painter.layout_job(title);
    let text_y = if title_lines == 1 && !show_time {
        (card.height() - title.size().y).max(0.0) / 2.0
    } else {
        3.0
    };
    let title_height = title.size().y;
    painter.galley(card.min + egui::vec2(6.0, text_y), title, ink);
    if show_time {
        calendar_line(
            &painter,
            egui::Rect::from_min_size(
                card.min + egui::vec2(6.0, text_y + title_height + 1.0),
                egui::vec2(card.width() - 11.0, 14.0),
            ),
            &time,
            font(TextRole::Tiny),
            ink,
            false,
        );
    }
    (response, resize_start, resize_end)
}

fn show_workspace_task_row(
    ui: &mut egui::Ui,
    task: &GoogleTask,
    favorite: bool,
    environment: ProductUiEnvironment,
    drag: Option<TaskDragPayload>,
    intents: &mut Vec<ProductIntent>,
) -> egui::Response {
    let identity = task.selection_identity();
    let palette = environment.palette;
    let width = ui.available_width();
    let title_label = if task.title.trim().is_empty() {
        "Без названия"
    } else {
        &task.title
    };
    let title_width = (width - 75.0).max(28.0);
    let mut title_job = egui::text::LayoutJob::simple_format(
        title_label.to_owned(),
        egui::TextFormat::simple(ui_font(TextRole::Body), palette.text_primary),
    );
    title_job.wrap.max_width = title_width;
    title_job.wrap.max_rows = 3;
    let title = ui.painter().layout_job(title_job);
    let due = task
        .due
        .is_some()
        .then(|| task_due_label(task, environment));
    const DUE_GAP: f32 = 3.0;
    const DUE_HEIGHT: f32 = 17.0;
    let title_height = title.size().y;
    let text_block = title_height
        + if due.is_some() {
            DUE_GAP + DUE_HEIGHT
        } else {
            0.0
        };
    let height = (text_block + if due.is_some() { 7.0 } else { 10.0 }).max(33.0);
    ui.push_id((&identity.task_list_id, &identity.task_id), |ui| {
        let (row, row_response) =
            ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
        let complete_hit =
            egui::Rect::from_min_size(row.min, egui::vec2(TASK_LEADING_ICON_GUTTER, height));
        let menu_hit = egui::Rect::from_min_size(
            egui::pos2(row.right() - 24.0, row.top()),
            egui::vec2(24.0, height),
        );
        let favorite_hit = menu_hit.translate(egui::vec2(-24.0, 0.0));
        let title_hit = egui::Rect::from_min_max(
            egui::pos2(complete_hit.right(), row.top()),
            egui::pos2(favorite_hit.left(), row.bottom()),
        );
        let can_edit = environment.external_services_enabled;
        let completion = ui.interact(
            complete_hit,
            ui.scope_id().with("complete"),
            if can_edit {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            },
        );
        completion.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::Role::CheckBox,
                can_edit,
                task.completed,
                format!("Отметить задачу: {title_label}"),
            )
        });
        let favorite_response = ui.interact(
            favorite_hit,
            ui.scope_id().with("favorite"),
            if can_edit {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            },
        );
        favorite_response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, can_edit, favorite, "Избранное")
        });
        let menu = crate::ui_controls::pointing(ui.interact(
            menu_hit,
            ui.scope_id().with("actions"),
            egui::Sense::click(),
        ))
        .on_hover_text("Действия задачи");
        menu.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Button,
                menu.enabled(),
                format!("Действия задачи: {title_label}"),
            )
        });
        let title_response = crate::ui_controls::pointing(ui.interact(
            title_hit,
            ui.scope_id().with("title"),
            if drag.is_some() {
                egui::Sense::click_and_drag()
            } else {
                egui::Sense::click()
            },
        ));
        if let Some(payload) = drag {
            title_response.dnd_set_drag_payload(payload);
            if title_response.dragged()
                && egui::DragAndDrop::has_payload_of_type::<TaskDragPayload>(ui.ctx())
            {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                if let Some(pointer) = title_response.interact_pointer_pos() {
                    paint_task_drag_badge(ui, palette, title_label, pointer);
                }
            }
        }
        show_task_action_menu(&menu, palette, &identity, favorite, can_edit, intents);
        title_response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), title_label)
        });
        let painter = ui.painter_at(row);
        if menu.hovered()
            || title_response.dragged()
            || title_response.hovered()
            || completion.hovered()
            || favorite_response.hovered()
        {
            painter.rect_filled(
                row,
                6.0,
                color_over(palette.selection, palette.surface, 0.28),
            );
        }
        let title_top = egui::pos2(title_hit.left() + 3.0, row.center().y - text_block / 2.0);
        // Keep completion, favorite and actions on the same baseline as the
        // first line, regardless of wrapping or an optional due-date chip.
        let line_center = title
            .rows
            .first()
            .map_or(title_height / 2.0, |line| line.rect().center().y);
        let center = egui::pos2(complete_hit.center().x, title_top.y + line_center);
        if task.completed {
            painter.circle_filled(center, 6.4, palette.primary_button_fill());
            paint_icon(
                &painter,
                egui::Rect::from_center_size(center, egui::vec2(10.0, 10.0)),
                Icon::Check,
                Color32::WHITE,
            );
        } else {
            painter.circle_stroke(center, 6.0, egui::Stroke::new(1.2, palette.text_secondary));
        }
        if can_edit
            && completion
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
        {
            intents.push(ProductIntent::SetTaskCompleted {
                identity: identity.clone(),
                completed: !task.completed,
            });
        }
        if favorite || favorite_response.hovered() || title_response.hovered() {
            paint_icon(
                &painter,
                egui::Rect::from_center_size(
                    egui::pos2(favorite_hit.center().x, center.y),
                    egui::vec2(14.0, 14.0),
                ),
                if favorite {
                    Icon::StarFilled
                } else {
                    Icon::Star
                },
                if favorite {
                    palette.accent
                } else {
                    palette.text_secondary
                },
            );
        }
        if can_edit
            && favorite_response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
        {
            intents.push(ProductIntent::SetTaskFavorite {
                identity: identity.clone(),
                favorite: !favorite,
            });
        }
        paint_icon(
            &painter,
            egui::Rect::from_center_size(
                egui::pos2(menu_hit.center().x, center.y),
                egui::vec2(15.0, 15.0),
            ),
            Icon::More,
            palette.accent,
        );
        painter.galley(title_top, title, palette.text_primary);
        if let Some(text) = due {
            let date = color_over(palette.text_secondary, palette.surface, 0.95);
            let tint = if task_policy::is_overdue(
                task,
                local_date(environment.now, environment.time_zone),
            ) {
                palette.overdue
            } else {
                date
            };
            let galley = painter.layout_no_wrap(text, ui_font(TextRole::Tiny), tint);
            let bounds = egui::Rect::from_min_size(
                title_top + egui::vec2(0.0, title_height + DUE_GAP),
                egui::vec2(galley.size().x + 24.0, DUE_HEIGHT),
            );
            painter.rect_filled(bounds, 6.0, color_over(tint, palette.surface, 0.06));
            painter.rect_stroke(
                bounds,
                6.0,
                egui::Stroke::new(1.0, palette.divider),
                egui::StrokeKind::Inside,
            );
            paint_icon(
                &painter,
                egui::Rect::from_center_size(
                    bounds.left_center() + egui::vec2(9.0, 0.0),
                    egui::vec2(11.0, 11.0),
                ),
                Icon::Clock,
                tint,
            );
            painter.galley(
                bounds.min + egui::vec2(17.0, (DUE_HEIGHT - galley.size().y) / 2.0),
                galley,
                tint,
            );
        }
        if title_response.clicked() {
            intents.push(ProductIntent::OpenTask(identity.clone()));
        }
        row_response
    })
    .inner
}

fn show_task_action_menu(
    trigger: &egui::Response,
    palette: UiPalette,
    identity: &TaskSelectionIdentity,
    favorite: bool,
    can_edit: bool,
    intents: &mut Vec<ProductIntent>,
) {
    use crate::ui_controls::{MenuActionTone, action_popup, menu_action};
    action_popup(trigger, palette, 195.0, |ui| {
        if menu_action(
            ui,
            palette,
            if can_edit { Icon::Edit } else { Icon::Info },
            if can_edit {
                "Редактировать"
            } else {
                "Открыть задачу"
            },
            true,
            MenuActionTone::Normal,
        )
        .clicked()
        {
            intents.push(if can_edit {
                ProductIntent::EditTask(identity.clone())
            } else {
                ProductIntent::OpenTask(identity.clone())
            });
            ui.close();
        }
        if menu_action(
            ui,
            palette,
            if favorite {
                Icon::StarFilled
            } else {
                Icon::Star
            },
            if favorite {
                "Убрать из избранного"
            } else {
                "В избранное"
            },
            can_edit,
            MenuActionTone::Normal,
        )
        .clicked()
        {
            intents.push(ProductIntent::SetTaskFavorite {
                identity: identity.clone(),
                favorite: !favorite,
            });
            ui.close();
        }
        ui.separator();
        if menu_action(
            ui,
            palette,
            Icon::Trash,
            "Удалить",
            can_edit,
            MenuActionTone::Destructive,
        )
        .clicked()
        {
            intents.push(ProductIntent::RequestTaskDeletion(identity.clone()));
            ui.close();
        }
    });
}

fn paint_task_drag_badge(ui: &egui::Ui, palette: UiPalette, title: &str, pointer: egui::Pos2) {
    let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("task-drag-preview"));
    // Visual only; don't register a widget above the drop target.
    let painter = ui.ctx().layer_painter(layer);
    let mut text = egui::text::LayoutJob::simple_format(
        title.to_owned(),
        egui::TextFormat::simple(ui_font(TextRole::Emphasis), palette.text_primary),
    );
    text.wrap.max_width = 188.0;
    text.wrap.max_rows = 1;
    let text = painter.layout_job(text);
    let size = egui::vec2(text.size().x + 42.0, 34.0);
    let viewport = ui.ctx().content_rect().shrink(5.0);
    let position = (pointer + egui::vec2(12.0, 14.0)).min((viewport.max - size).max(viewport.min));
    let rect = egui::Rect::from_min_size(position, size);
    let shadow = egui::Shadow {
        offset: [0, 3],
        blur: 10,
        spread: 0,
        color: Color32::from_black_alpha(42),
    };
    painter.add(shadow.as_shape(rect, 9.0));
    painter.rect(
        rect,
        9.0,
        palette.surface,
        egui::Stroke::new(1.0, palette.accent),
        egui::StrokeKind::Inside,
    );
    paint_icon(
        &painter,
        egui::Rect::from_center_size(
            rect.left_center() + egui::vec2(15.0, 0.0),
            egui::Vec2::splat(15.0),
        ),
        Icon::Tasks,
        palette.accent,
    );
    painter.galley(
        egui::pos2(rect.left() + 28.0, rect.center().y - text.size().y / 2.0),
        text,
        palette.text_primary,
    );
}

#[allow(clippy::too_many_arguments)] // The visible index is part of the row's drag context.
fn show_task_row_with_drag(
    ui: &mut egui::Ui,
    task: &GoogleTask,
    visual_index: usize,
    favorite: bool,
    environment: ProductUiEnvironment,
    sort_mode: TaskSortMode,
    allow_move: bool,
    intents: &mut Vec<ProductIntent>,
) {
    let enabled = environment.external_services_enabled;
    let drag =
        (enabled && ((sort_mode.allows_reorder() && !task.completed) || allow_move)).then(|| {
            TaskDragPayload {
                visual_index,
                identity: task.selection_identity(),
                parent: task.parent.clone(),
                completed: task.completed,
                due: task.due,
            }
        });
    let row = show_workspace_task_row(ui, task, favorite, environment, drag, intents);
    if !enabled {
        return;
    }
    let destination = row
        .dnd_hover_payload::<TaskDragPayload>()
        .as_deref()
        .and_then(|payload| task_drop_intent(payload, task, visual_index, sort_mode, allow_move));
    if let Some(intent) = destination {
        ui.painter_at(row.rect).hline(
            row.rect.left() + 7.0..=row.rect.right() - 7.0,
            if matches!(intent, ProductIntent::ReorderTaskAfter { .. }) {
                row.rect.bottom() - 1.0
            } else {
                row.rect.top() + 1.0
            },
            egui::Stroke::new(2.0, environment.palette.accent),
        );
        if row.dnd_release_payload::<TaskDragPayload>().is_some() {
            intents.push(intent);
        }
    }
}

fn task_drop_intent(
    payload: &TaskDragPayload,
    target: &GoogleTask,
    visual_index: usize,
    sort_mode: TaskSortMode,
    allow_move: bool,
) -> Option<ProductIntent> {
    let target_identity = target.selection_identity();
    if payload.identity == target_identity {
        return None;
    }
    if payload.identity.task_list_id != target.task_list_id {
        return allow_move.then(|| ProductIntent::MoveTaskToBoard {
            identity: payload.identity.clone(),
            destination_task_list_id: target.task_list_id.clone(),
        });
    }
    (sort_mode.allows_due_pair(payload.due, target.due)
        && !payload.completed
        && !target.completed
        && payload.parent == target.parent)
        .then(|| {
            // Moving onto an adjacent lower row must actually swap them,
            // not place the source before the target where it already was.
            if payload.visual_index < visual_index {
                ProductIntent::ReorderTaskAfter {
                    identity: payload.identity.clone(),
                    after: target_identity,
                }
            } else {
                ProductIntent::ReorderTaskBefore {
                    identity: payload.identity.clone(),
                    before: target_identity,
                }
            }
        })
}

fn task_move_to_board_intent(
    payload: &TaskDragPayload,
    destination_task_list_id: &str,
) -> Option<ProductIntent> {
    (payload.identity.task_list_id != destination_task_list_id).then(|| {
        ProductIntent::MoveTaskToBoard {
            identity: payload.identity.clone(),
            destination_task_list_id: destination_task_list_id.to_owned(),
        }
    })
}

fn event_create_unavailable(
    status: WorkspaceUiStatus,
    external_services_enabled: bool,
    has_writable_calendar: bool,
) -> Option<&'static str> {
    if !external_services_enabled {
        return Some("В режиме просмотра нельзя создавать события.");
    }
    match status {
        WorkspaceUiStatus::Ready if has_writable_calendar => None,
        WorkspaceUiStatus::Ready => Some("Нет календаря, доступного для записи."),
        WorkspaceUiStatus::VerificationRequired => {
            Some("Сначала нажмите «Обновить», чтобы проверить предыдущее изменение в Google.")
        }
        WorkspaceUiStatus::Offline | WorkspaceUiStatus::Stale | WorkspaceUiStatus::Failed => {
            Some("Чтобы создать событие, сначала обновите данные из Google.")
        }
        WorkspaceUiStatus::Loading => Some("Дождитесь окончания синхронизации."),
        WorkspaceUiStatus::SetupRequired | WorkspaceUiStatus::SigningIn => {
            Some("Чтобы создать событие, подключите аккаунт Google.")
        }
        WorkspaceUiStatus::Demo => Some("В режиме просмотра нельзя создавать события."),
    }
}

fn status_label(status: WorkspaceUiStatus) -> &'static str {
    match status {
        WorkspaceUiStatus::Loading => "Синхронизация…",
        WorkspaceUiStatus::SetupRequired => "Подключите Google",
        WorkspaceUiStatus::SigningIn => "Ожидается вход в браузере…",
        WorkspaceUiStatus::Demo => "Демо-данные · только просмотр",
        WorkspaceUiStatus::Ready => "Google Calendar",
        WorkspaceUiStatus::Offline => "Офлайн",
        WorkspaceUiStatus::VerificationRequired => "Нужна проверка изменения",
        WorkspaceUiStatus::Stale => "Сохранённые данные",
        WorkspaceUiStatus::Failed => "Ошибка обновления",
    }
}

#[cfg(test)]
fn task_form_data(title: &str, notes: &str, due: &str) -> Result<TaskFormData, &'static str> {
    task_form_data_with_reminder(title, notes, due, false, "", chrono_tz::UTC)
}

fn task_form_data_with_reminder(
    title: &str,
    notes: &str,
    due: &str,
    reminder_enabled: bool,
    reminder_at: &str,
    time_zone: Tz,
) -> Result<TaskFormData, &'static str> {
    let title = title.trim();
    if title.is_empty() {
        return Err("Введите название задачи.");
    }
    let due = if due.trim().is_empty() {
        None
    } else {
        Some(DateOnly::parse(due.trim()).map_err(|_| "Укажите срок в формате YYYY-MM-DD.")?)
    };
    let notes = (!notes.trim().is_empty()).then(|| notes.to_owned());
    let local_reminder_at = if reminder_enabled {
        let local = NaiveDateTime::parse_from_str(reminder_at.trim(), "%Y-%m-%d %H:%M:%S")
            .map_err(|_| "Укажите напоминание в формате YYYY-MM-DD HH:MM:SS.")?;
        let zoned = match time_zone.from_local_datetime(&local) {
            chrono::LocalResult::Single(value) => value,
            chrono::LocalResult::Ambiguous(_, _) => {
                return Err("Это местное время неоднозначно из-за перехода часов.");
            }
            chrono::LocalResult::None => {
                return Err("Это местное время не существует из-за перехода часов.");
            }
        };
        Some(zoned.with_timezone(&Utc))
    } else {
        None
    };
    Ok(TaskFormData {
        title: title.to_owned(),
        notes,
        due,
        local_reminder_at,
    })
}

fn task_list_form_data(title: &str) -> Result<TaskListFormData, &'static str> {
    let title = title.trim();
    if title.is_empty() {
        return Err("Введите название списка.");
    }
    Ok(TaskListFormData {
        title: title.to_owned(),
    })
}

fn event_form_data(
    title: &str,
    start: &str,
    end: &str,
    all_day: bool,
    time_zone_id: &str,
) -> Result<EventDraft, &'static str> {
    let summary = title.trim();
    if summary.is_empty() {
        return Err("Введите название события.");
    }
    let (start, end) = if all_day {
        let start =
            DateOnly::parse(start.trim()).map_err(|_| "Укажите начало в формате YYYY-MM-DD.")?;
        let inclusive_end = DateOnly::parse(end.trim())
            .map_err(|_| "Укажите последний день в формате YYYY-MM-DD.")?;
        if inclusive_end < start {
            return Err("Последний день не может быть раньше даты начала.");
        }
        let exclusive_end = inclusive_end
            .checked_add_days(1)
            .ok_or("Дата окончания выходит за пределы календаря.")?;
        (
            EventTimeDraft::AllDay(start),
            EventTimeDraft::AllDay(exclusive_end),
        )
    } else {
        let time_zone = time_zone_id
            .parse::<Tz>()
            .map_err(|_| "Выберите поддерживаемый часовой пояс.")?;
        let start = timed_event_time(start, time_zone, time_zone_id)?;
        let end = timed_event_time(end, time_zone, time_zone_id)?;
        let (
            EventTimeDraft::Timed {
                instant: start_instant,
                ..
            },
            EventTimeDraft::Timed {
                instant: end_instant,
                ..
            },
        ) = (&start, &end)
        else {
            return Err("Не удалось определить время события.");
        };
        if start_instant >= end_instant {
            return Err("Окончание должно быть позже начала.");
        }
        (start, end)
    };
    Ok(EventDraft {
        summary: summary.to_owned(),
        location: None,
        start,
        end,
    })
}

fn adjust_end_after_selecting_start(editor: &mut EventEditorDraft, old_start: &str, zone: Tz) {
    if editor.all_day {
        let (Some(old), Some(new), Some(end)) = (
            ui_date_picker::date_part(old_start),
            ui_date_picker::date_part(&editor.start),
            ui_date_picker::date_part(&editor.end),
        ) else {
            return;
        };
        if new > end {
            let duration = (end.as_naive_date() - old.as_naive_date())
                .num_days()
                .max(0);
            editor.end = new.checked_add_days(duration).unwrap_or(new).to_string();
        }
        return;
    }

    let parse = |value: &str| match timed_event_time(value, zone, zone.name()) {
        Ok(EventTimeDraft::Timed { instant, .. }) => Some(instant),
        _ => None,
    };
    let (Some(old), Some(new), Some(end)) =
        (parse(old_start), parse(&editor.start), parse(&editor.end))
    else {
        // The same form validator still rejects a malformed order or a DST gap.
        return;
    };
    if new >= end {
        let old_duration = end.signed_duration_since(old);
        let duration = if old_duration > Duration::zero() {
            old_duration
        } else {
            Duration::hours(1)
        };
        if let Some(adjusted) = new.checked_add_signed(duration) {
            editor.end = adjusted
                .with_timezone(&zone)
                .format("%Y-%m-%d %H:%M")
                .to_string();
        }
    }
}

fn event_time_fields_for_mode(start: &str, end: &str, all_day: bool) -> (String, String) {
    if all_day {
        let start = start.split_once(' ').map_or(start, |(date, _)| date);
        let end = end.split_once(' ').map_or(end, |(date, _)| date);
        return (start.to_owned(), end.to_owned());
    }
    let start = DateOnly::parse(start.trim())
        .map(|date| format!("{date} 09:00"))
        .unwrap_or_else(|_| start.to_owned());
    let end = DateOnly::parse(end.trim())
        .map(|date| format!("{date} 10:00"))
        .unwrap_or_else(|_| end.to_owned());
    (start, end)
}

fn timed_event_time(
    value: &str,
    time_zone: Tz,
    time_zone_id: &str,
) -> Result<EventTimeDraft, &'static str> {
    let local = NaiveDateTime::parse_from_str(value.trim(), "%Y-%m-%d %H:%M")
        .map_err(|_| "Укажите дату и время в формате YYYY-MM-DD HH:MM.")?;
    let zoned = match time_zone.from_local_datetime(&local) {
        chrono::LocalResult::Single(value) => value,
        chrono::LocalResult::Ambiguous(_, _) => {
            return Err("Это местное время неоднозначно при переходе на летнее время.");
        }
        chrono::LocalResult::None => {
            return Err("Это местное время не существует из-за перехода часового пояса.");
        }
    };
    Ok(EventTimeDraft::Timed {
        instant: zoned.with_timezone(&zoned.offset().fix()),
        time_zone: Some(time_zone_id.to_owned()),
    })
}

fn calendar_content_label(state: CalendarContentState) -> &'static str {
    match state {
        CalendarContentState::HasContent => "",
        CalendarContentState::EmptyRange => "На этот период событий и задач нет.",
        CalendarContentState::UnknownRange => "Данные за этот период ещё не загружены.",
        CalendarContentState::NoResults => "Поиск не нашёл совпадений.",
    }
}

fn task_filter_label(filter: TaskWorkspaceFilter) -> &'static str {
    match filter {
        TaskWorkspaceFilter::All => "Все",
        TaskWorkspaceFilter::Today => "Сегодня",
        TaskWorkspaceFilter::Upcoming => "Предстоящие",
        TaskWorkspaceFilter::Overdue => "Просроченные",
        TaskWorkspaceFilter::WithoutDue => "Без срока",
    }
}

fn completed_task_identities(
    snapshot: &WorkspaceSnapshot,
    selected_task_list_id: Option<&str>,
) -> Vec<TaskSelectionIdentity> {
    let mut identities = snapshot
        .tasks
        .iter()
        .filter(|task| {
            task.completed
                && !task.deleted
                && selected_task_list_id.is_none_or(|selected| task.task_list_id == selected)
        })
        .map(GoogleTask::selection_identity)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    identities.sort_by(|left, right| {
        (&left.task_list_id, &left.task_id).cmp(&(&right.task_list_id, &right.task_id))
    });
    identities
}

fn task_presentation_label(presentation: TaskWorkspacePresentation) -> &'static str {
    match presentation {
        TaskWorkspacePresentation::List => "Список",
        TaskWorkspacePresentation::Columns => "Колонки",
    }
}

fn task_due_label(task: &GoogleTask, environment: ProductUiEnvironment) -> String {
    if task.completed {
        return "Готово".to_owned();
    }
    match task.due {
        None => "Без срока".to_owned(),
        Some(due) if due == local_date(environment.now, environment.time_zone) => {
            "Сегодня".to_owned()
        }
        Some(due)
            if due.checked_add_days(-1)
                == Some(local_date(environment.now, environment.time_zone)) =>
        {
            "Завтра".to_owned()
        }
        Some(due) if due < local_date(environment.now, environment.time_zone) => {
            "Просрочено".to_owned()
        }
        Some(due) => due.to_string(),
    }
}

fn local_date(instant: DateTime<Utc>, time_zone: Tz) -> DateOnly {
    let local = instant.with_timezone(&time_zone).date_naive();
    DateOnly::from_ymd(local.year(), local.month(), local.day())
        .expect("chrono dates are within DateOnly range")
}

fn day_heading(date: DateOnly) -> String {
    let weekday = match date.as_naive_date().weekday().num_days_from_monday() {
        0 => "ПН",
        1 => "ВТ",
        2 => "СР",
        3 => "ЧТ",
        4 => "ПТ",
        5 => "СБ",
        _ => "ВС",
    };
    format!("{weekday} {}", date.day())
}

fn weekday_headers(first_weekday: u32) -> [&'static str; 7] {
    let first_weekday = if (1..=7).contains(&first_weekday) {
        first_weekday
    } else {
        2
    };
    let weekdays = ["ВС", "ПН", "ВТ", "СР", "ЧТ", "ПТ", "СБ"];
    std::array::from_fn(|index| {
        let weekday = ((first_weekday - 1 + index as u32) % 7) as usize;
        weekdays[weekday]
    })
}

fn event_time_label(event: &CalendarEvent, time_zone: Tz) -> String {
    if let Some(instant) = &event.start.instant {
        return instant
            .with_timezone(&time_zone)
            .format("%H:%M")
            .to_string();
    }
    event
        .start
        .date_only
        .map_or_else(String::new, |date| format!("Весь день · {date}"))
}

fn range_caption(range: &CalendarDateRange, mode: CalendarPresentationMode) -> String {
    let start = range.start.with_timezone(&range.time_zone).date_naive();
    if mode == CalendarPresentationMode::Month {
        return format!("{} {}", russian_month(start.month()), start.year());
    }
    let last = (range.end_exclusive - Duration::seconds(1))
        .with_timezone(&range.time_zone)
        .date_naive();
    if start == last {
        format!(
            "{} {} {}",
            start.day(),
            russian_month(start.month()),
            start.year()
        )
    } else {
        format!(
            "{} {} – {} {} {}",
            start.day(),
            russian_month(start.month()),
            last.day(),
            russian_month(last.month()),
            last.year()
        )
    }
}

fn russian_month(month: u32) -> &'static str {
    match month {
        1 => "января",
        2 => "февраля",
        3 => "марта",
        4 => "апреля",
        5 => "мая",
        6 => "июня",
        7 => "июля",
        8 => "августа",
        9 => "сентября",
        10 => "октября",
        11 => "ноября",
        _ => "декабря",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ProductIntent, ProductTransport, ProductUiEnvironment, ProductUiState, ProductWorkspace,
        SupportProvider, TaskDragPayload, WorkspaceUiStatus, calendar_content_label,
        event_form_data, event_reminder_fire_date, event_save_intent, event_time_fields_for_mode,
        range_caption, status_label, task_drop_intent, task_due_label, task_form_data,
        task_form_data_with_reminder, task_list_form_data, task_move_to_board_intent,
        weekday_headers,
    };
    use crate::calendar_ranges::CalendarPresentationMode;
    use crate::domain::{
        CalendarEvent, CalendarEventIdentity, CalendarInfo, DateOnly, GoogleTask, TaskList,
    };
    use crate::google_mutations::EventTimeDraft;
    use crate::macos_notifications::{
        NotificationAlertStyle, NotificationAuthorization, NotificationSetting, NotificationStatus,
    };
    use crate::shortcut_preferences::{
        WorkspaceShortcutAction as ShortcutAction, WorkspaceShortcutBinding as ShortcutBinding,
        WorkspaceShortcutSettings,
    };
    use crate::task_ordering::TaskSortMode;
    use crate::task_policy::{TaskWorkspaceFilter, TaskWorkspacePresentation};
    use crate::ui_preferences::{AppearancePreference, CalendarWeekStart};
    use crate::workspace_snapshot::WorkspaceSnapshot;
    use chrono::{DateTime, TimeZone, Utc};
    use chrono_tz::Tz;
    use eframe::egui;
    use std::collections::HashSet;

    fn product_test_context() -> egui::Context {
        let context = egui::Context::default();
        crate::ui_typography::install(&context);
        context
    }

    #[test]
    fn sidebar_header_keeps_sources_clickable_above_footer_in_narrow_viewport() {
        let context = product_test_context();
        context.enable_accesskit();
        let mut state = ProductUiState::default();
        state.set_demo_mode(true);
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.calendars = [
            ("synthetic-a", "Основной календарь", "writer"),
            ("synthetic-b", "Искомый календарь", "reader"),
        ]
        .into_iter()
        .map(|(id, title, access)| CalendarInfo {
            id: id.to_owned(),
            title: title.to_owned(),
            access_role: access.to_owned(),
            time_zone_id: None,
            color_hex: None,
            default_reminders: None,
        })
        .collect();

        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(820.0, 560.0));
        let run = |state: &mut ProductUiState, events| {
            let mut intents = Vec::new();
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    intents = state.show(ui, &snapshot, environment(), WorkspaceUiStatus::Demo);
                },
            );
            output.textures_delta.clear();
            (output, intents)
        };
        run(&mut state, Vec::new());
        let (output, _) = run(&mut state, Vec::new());
        let source = visible_label(&output, "Искомый календарь")
            .expect("sidebar source is painted inside the visible scroll area");
        let footer = visible_label(&output, "Демо-пространство")
            .expect("account status is painted inside the sidebar");
        assert!(
            source.y < footer.y && footer.y > 480.0,
            "source rows precede the pinned footer"
        );
        assert!(source.x < 225.0, "source is in the left pane");

        let check = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(shape)
                    if shape.rect.width() == 14.0
                        && shape.rect.height() == 14.0
                        && (shape.rect.center().y - source.y).abs() <= 1.0 =>
                {
                    Some(shape.rect)
                }
                _ => None,
            })
            .expect("matching trailing checkbox art");
        assert!(check.center().x > 198.0 && check.right() < 228.0);
        let tree = output
            .platform_output
            .accesskit_update
            .expect("sidebar accessibility tree");
        let matches: Vec<_> = tree
            .nodes
            .iter()
            .filter(|(_, node)| node.label() == Some("Показывать календарь Искомый календарь"))
            .collect();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].1.role(), egui::accesskit::Role::CheckBox);
        let source_points = [
            source,                                    // title
            egui::pos2(23.0, source.y),                // source dot
            egui::pos2(check.left() - 35.0, source.y), // whitespace before lock and check
            check.center(),                            // check
        ];
        for (index, point) in source_points.into_iter().enumerate() {
            let (hover, _) = run(&mut state, vec![egui::Event::PointerMoved(point)]);
            assert_eq!(
                hover.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand
            );
            let mut visibility_intents = Vec::new();
            for pressed in [true, false] {
                let (_, intents) = run(
                    &mut state,
                    vec![
                        egui::Event::PointerMoved(point),
                        egui::Event::PointerButton {
                            pos: point,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
                visibility_intents.extend(intents.into_iter().filter(|intent| {
                    matches!(intent, ProductIntent::ToggleCalendarVisibility { .. })
                }));
            }
            let visible = index % 2 == 1;
            assert_eq!(
                visibility_intents,
                vec![ProductIntent::ToggleCalendarVisibility {
                    calendar_id: "synthetic-b".to_owned(),
                    visible,
                }],
                "each row target toggles once: {point:?}"
            );
            let visible_ids = state.visible_calendar_ids.as_ref().unwrap();
            assert!(visible_ids.contains("synthetic-a"));
            assert_eq!(visible_ids.contains("synthetic-b"), visible);
        }
        assert_eq!(state.selected_calendar_id.as_deref(), Some("synthetic-b"));
    }

    #[test]
    fn calendar_grid_uses_action_or_default_cursor_without_changing_search_caret() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.set_demo_mode(true);
        let snapshot = WorkspaceSnapshot::empty();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(920.0, 620.0));
        let mut render = |events| {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    state.show(ui, &snapshot, environment(), WorkspaceUiStatus::Demo);
                },
            );
            output.textures_delta.clear();
            output
        };
        render(Vec::new());
        let output = render(Vec::new());
        let notice = visible_label(&output, "Данные за этот период ещё не загружены.")
            .expect("calendar workspace renders its status message");
        let input = visible_label(&output, "Поиск событий")
            .expect("calendar workspace renders an editable search field");
        let icon = |out: egui::FullOutput| out.platform_output.cursor_icon;
        assert_eq!(
            icon(render(vec![egui::Event::PointerMoved(notice)])),
            egui::CursorIcon::Default
        );
        assert_ne!(
            icon(render(vec![egui::Event::PointerMoved(egui::pos2(
                420.0, 300.0
            ))])),
            egui::CursorIcon::Text
        );
        assert_eq!(
            icon(render(vec![egui::Event::PointerMoved(input)])),
            egui::CursorIcon::Text
        );
    }

    #[test]
    fn compact_calendar_header_keeps_date_and_actions_on_one_line_and_sidebar_reopens() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.set_demo_mode(true);
        let snapshot = WorkspaceSnapshot::empty();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 680.0));
        let render = |state: &mut ProductUiState, events| {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    state.show(ui, &snapshot, environment(), WorkspaceUiStatus::Demo);
                },
            );
            output.textures_delta.clear();
            output
        };
        let click = |state: &mut ProductUiState, point| {
            let hovered = render(state, vec![egui::Event::PointerMoved(point)]);
            assert_eq!(
                hovered.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand
            );
            for pressed in [true, false] {
                render(
                    state,
                    vec![egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                );
            }
        };
        render(&mut state, Vec::new());
        let shown = render(&mut state, Vec::new());
        let today = visible_label(&shown, "Сегодня").unwrap();
        let create = visible_label(&shown, "Событие").unwrap();
        assert!(
            (today.y - create.y).abs() < 5.0,
            "controls share the calendar header row"
        );
        assert!(create.x < screen.right() - 20.0);
        click(&mut state, egui::pos2(208.0, 20.0));
        assert!(!state.sidebar_visible);
        let hidden = render(&mut state, Vec::new());
        assert!(visible_label(&hidden, "Календари").is_none());
        assert!(visible_label(&hidden, "Поиск событий").is_some());
        click(&mut state, egui::pos2(104.0, 20.0));
        assert!(state.sidebar_visible);
    }

    #[test]
    fn sidebar_source_headings_are_noninteractive_not_text_selection() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.set_demo_mode(true);
        let snapshot = WorkspaceSnapshot::empty();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(920.0, 620.0));
        let render = |state: &mut ProductUiState, events| {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(rect),
                    events,
                    ..Default::default()
                },
                |ui| {
                    state.show(ui, &snapshot, environment(), WorkspaceUiStatus::Demo);
                },
            );
            output.textures_delta.clear();
            output
        };
        for (workspace, label) in [
            (ProductWorkspace::Calendar, "Календари"),
            (ProductWorkspace::Tasks, "Списки задач"),
        ] {
            state.workspace = workspace;
            render(&mut state, Vec::new());
            let frame = render(&mut state, Vec::new());
            let position = visible_label(&frame, label).expect("sidebar source heading");
            let hover = render(&mut state, vec![egui::Event::PointerMoved(position)]);
            assert_eq!(hover.platform_output.cursor_icon, egui::CursorIcon::Default);
        }
    }

    #[test]
    fn sidebar_inline_task_list_actions_do_not_also_select_the_row() {
        let context = product_test_context();
        context.enable_accesskit();
        let mut state = ProductUiState {
            workspace: ProductWorkspace::Tasks,
            selected_task_list_id: Some("selected".to_owned()),
            ..Default::default()
        };
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.task_lists = [("selected", "Текущий список"), ("work", "Работа")]
            .into_iter()
            .map(|(id, title)| TaskList {
                id: id.to_owned(),
                title: title.to_owned(),
                updated: None,
            })
            .collect();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(920.0, 620.0));
        let render = |state: &mut ProductUiState, events| {
            let mut intents = Vec::new();
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| state.show_sidebar(ui, &snapshot, WorkspaceUiStatus::Ready, &mut intents),
            );
            output.textures_delta.clear();
            (output, intents)
        };
        render(&mut state, Vec::new());
        let initial = render(&mut state, Vec::new()).0;
        let tree = initial
            .platform_output
            .accesskit_update
            .expect("sidebar AX nodes");
        let bounds = |label: &str| {
            tree.nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.label() == Some(label))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| panic!("missing AX target {label}"))
        };
        let row = bounds("Работа");
        let rename = bounds("Переименовать список «Работа»");
        let delete = bounds("Удалить список «Работа»");
        assert!(row.x1 <= rename.x0 && rename.x1 < delete.x0);
        let press = |state: &mut ProductUiState, rect: egui::accesskit::Rect| {
            let pos = egui::pos2(
                ((rect.x0 + rect.x1) / 2.0) as f32,
                ((rect.y0 + rect.y1) / 2.0) as f32,
            );
            let hover = render(state, vec![egui::Event::PointerMoved(pos)]).0;
            assert_eq!(
                hover.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand
            );
            [true, false]
                .into_iter()
                .flat_map(|pressed| {
                    render(
                        state,
                        vec![egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        }],
                    )
                    .1
                })
                .collect::<Vec<_>>()
        };
        assert!(press(&mut state, rename).is_empty());
        let editor = state.task_list_editor.take().expect("rename draft");
        assert_eq!(editor.identity.as_deref(), Some("work"));
        assert!(!editor.delete_confirmation);
        assert!(press(&mut state, delete).is_empty());
        let editor = state
            .task_list_editor
            .take()
            .expect("delete confirmation draft");
        assert_eq!(editor.identity.as_deref(), Some("work"));
        assert!(editor.delete_confirmation);
        assert_eq!(state.selected_task_list_id.as_deref(), Some("selected"));
    }

    #[test]
    fn empty_task_search_does_not_render_empty_cards_in_either_layout() {
        let context = product_test_context();
        let mut state = ProductUiState {
            task_search: "impossible phrase".to_owned(),
            ..Default::default()
        };
        let palette = state.palette;
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.task_lists.push(TaskList {
            id: "list-1".to_owned(),
            title: "Test board".to_owned(),
            updated: None,
        });
        snapshot.tasks.push(task(None, false));
        for mode in [
            TaskWorkspacePresentation::List,
            TaskWorkspacePresentation::Columns,
        ] {
            state.task_presentation = mode;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 540.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    state.show_tasks(
                        ui,
                        &snapshot,
                        environment(),
                        WorkspaceUiStatus::Ready,
                        &mut Vec::new(),
                    )
                },
            );
            output.textures_delta.clear();
            let messages = output
                .shapes
                .iter()
                .filter(|entry| {
                    matches!(&entry.shape,
                        egui::Shape::Text(text) if text.galley.job.text == "Ничего не найдено"
                    )
                })
                .count();
            assert_eq!(messages, 1);
            assert!(visible_label(&output, "Test board").is_none());
            assert!(!output.shapes.iter().any(|entry| matches!(&entry.shape,
                egui::Shape::Rect(rect) if rect.rect.width() > 200.0 && rect.rect.height() > 40.0
                    && rect.fill == palette.surface && rect.stroke.color == palette.divider
            )), "an empty search must not paint the list/board card");
        }
    }

    #[test]
    fn sign_out_sheet_requires_explicit_confirmation_without_removing_settings_state() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.set_settings_open(true);
        state.set_google_sign_out_available(true);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(740.0, 620.0));
        let render = |state: &mut ProductUiState, events| {
            let mut intents = Vec::new();
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| state.show_settings_sheet(ui.ctx(), environment(), &mut intents),
            );
            output.textures_delta.clear();
            (output, intents)
        };
        for (confirm, label) in [(false, "Отмена"), (true, "Выйти")] {
            state.google_sign_out_confirmation = true;
            render(&mut state, Vec::new());
            let (before, intents) = render(&mut state, Vec::new());
            assert!(intents.is_empty());
            assert!(visible_label(&before, "Выйти из аккаунта Google?").is_some());
            assert!(
                visible_label(&before, "Настройки").is_none(),
                "one modal at a time"
            );
            let pos = visible_label(&before, label).expect("confirmation control");
            let mut effects = Vec::new();
            for pressed in [true, false] {
                effects.extend(
                    render(
                        &mut state,
                        vec![
                            egui::Event::PointerMoved(pos),
                            egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ],
                    )
                    .1,
                );
            }
            assert_eq!(
                effects,
                if confirm {
                    vec![ProductIntent::SignOut]
                } else {
                    Vec::new()
                }
            );
            assert!(!state.google_sign_out_confirmation);
            assert!(state.settings_open);
        }
    }

    fn visible_label(output: &egui::FullOutput, label: &str) -> Option<egui::Pos2> {
        output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => {
                    let center = text.pos + text.galley.size() / 2.0;
                    clipped.clip_rect.contains(center).then_some(center)
                }
                _ => None,
            })
    }

    fn chrome_wheel(delta: egui::Vec2) -> egui::Event {
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn toolbar_refresh_emits_once_and_is_blocked_while_sync_or_write_is_in_flight() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(280.0, 100.0));
        let position = egui::pos2(16.0, 16.0);
        let frame = |state: &ProductUiState, status, events| {
            let mut intents = Vec::new();
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| state.show_toolbar_refresh(ui, environment(), status, &mut intents),
            );
            output.textures_delta.clear();
            intents
        };
        let click = |state: &ProductUiState, status| -> Vec<_> {
            frame(state, status, vec![egui::Event::PointerMoved(position)]);
            [true, false]
                .into_iter()
                .flat_map(|pressed| {
                    frame(
                        state,
                        status,
                        vec![egui::Event::PointerButton {
                            pos: position,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        }],
                    )
                })
                .collect()
        };
        assert_eq!(
            click(&state, WorkspaceUiStatus::Ready),
            vec![ProductIntent::Refresh]
        );
        assert!(click(&state, WorkspaceUiStatus::Loading).is_empty());
        state.set_toolbar_refresh_blocked(true);
        assert!(click(&state, WorkspaceUiStatus::Ready).is_empty());
    }

    #[test]
    fn primary_task_action_and_provider_selection_use_their_shared_palette_roles() {
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let context = product_test_context();
            let mut state = ProductUiState::default();
            state.set_theme(theme);
            let palette = state.palette();
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(740.0, 620.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    super::icon_text_button(
                        ui,
                        palette,
                        crate::ui_icons::Icon::Plus,
                        "Создать задачу",
                        true,
                        true,
                    );
                    state.show_support_contents(ui, &mut Vec::new());
                },
            );
            output.textures_delta.clear();
            let create = visible_label(&output, "Создать задачу").expect("CTA paint");
            let fill = crate::ui_controls::soft_button_fill(palette, true, false);
            assert!(output.shapes.iter().any(|entry| matches!(&entry.shape,
                egui::Shape::Rect(rect) if rect.rect.contains(create) && rect.fill == fill
            )));
            let composite =
                super::color_over(palette.accent, palette.surface, f32::from(fill.a()) / 255.0);
            assert!(super::calendar_contrast(palette.accent, composite) >= 4.5);

            for (label, ink) in [
                ("Создать задачу", palette.accent),
                ("CloudTips", palette.accent),
                ("Boosty", palette.text_primary),
            ] {
                assert!(
                    output.shapes.iter().any(|entry| match &entry.shape {
                        egui::Shape::Text(text) => {
                            text.galley.job.text == label
                                && text
                                    .galley
                                    .job
                                    .sections
                                    .iter()
                                    .all(|section| section.format.color == ink)
                        }
                        _ => false,
                    }),
                    "{label} uses the correct color role in {theme:?}"
                );
            }
        }
    }

    #[test]
    fn support_sheet_has_one_title_compact_qr_and_clickable_fixed_footer() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.set_theme(context.theme());
        state.set_settings_open(true);
        state.support_open = true;
        let accent = state.palette().accent;
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(740.0, 620.0));
        let render = |state: &mut ProductUiState, events| {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| state.show_settings_sheet(ui.ctx(), environment(), &mut Vec::new()),
            );
            output.textures_delta.clear();
            output
        };
        render(&mut state, Vec::new());
        let shown = render(&mut state, Vec::new());
        assert!(visible_label(&shown, "Настройки").is_none());
        let heading = visible_label(&shown, "Поддержать автора").expect("single sheet title");
        assert!(
            (heading.x - screen.center().x).abs() <= 2.0,
            "support title centered: {heading:?}"
        );
        let provider = visible_label(&shown, "CloudTips").expect("visible provider selector");
        let open = visible_label(&shown, "Открыть CloudTips").expect("visible support action");
        let done = visible_label(&shown, "Готово").expect("visible footer");
        assert!(provider.y - heading.y < 90.0);
        assert!(done.y > open.y && done.y - open.y < 78.0);
        assert!(screen.contains(done));
        assert!(shown.shapes.iter().any(|entry| {
            match &entry.shape {
                egui::Shape::Text(text) => {
                    text.galley.job.text == "Готово"
                        && text
                            .galley
                            .job
                            .sections
                            .iter()
                            .all(|section| section.format.color == accent)
                }
                _ => false,
            }
        }));
        for pressed in [true, false] {
            render(
                &mut state,
                vec![
                    egui::Event::PointerMoved(done),
                    egui::Event::PointerButton {
                        pos: done,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert!(!state.settings_open && !state.support_open);
    }

    #[test]
    fn settings_body_scroll_keeps_header_and_footer_fixed_without_top_gap() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.set_settings_open(true);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(740.0, 490.0));
        let mut time = 0.0;
        let mut render = |events| {
            time += 1.0 / 60.0;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    time: Some(time),
                    ..Default::default()
                },
                |ui| state.show_settings_sheet(ui.ctx(), environment(), &mut Vec::new()),
            );
            output.textures_delta.clear();
            output
        };
        render(Vec::new());
        let before = render(Vec::new());
        let header = visible_label(&before, "Настройки").expect("visible settings header");
        let account = visible_label(&before, "Подключение Google").expect("visible first card");
        let footer = visible_label(&before, "Готово").expect("visible settings footer");
        assert!(
            (16.0..70.0).contains(&(account.y - header.y)) && screen.contains(footer),
            "settings header={header:?} account={account:?} footer={footer:?}"
        );
        render(vec![
            egui::Event::PointerMoved(screen.center()),
            chrome_wheel(egui::vec2(0.0, -650.0)),
        ]);
        let mut after = render(Vec::new());
        for _ in 0..20 {
            after = render(Vec::new());
        }
        assert_eq!(visible_label(&after, "Настройки"), Some(header));
        assert_eq!(visible_label(&after, "Готово"), Some(footer));
        assert!(visible_label(&after, "Подключение Google").is_none());
    }

    #[test]
    fn task_filter_and_dropdowns_use_shared_controls_and_emit_typed_changes() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        let palette = state.palette();
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.task_lists.push(TaskList {
            id: "list-1".to_owned(),
            title: "Test board".to_owned(),
            updated: None,
        });
        let mut completed = task(None, true);
        completed.title = "Completed fixture".to_owned();
        snapshot.tasks.push(completed);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(555.0, 480.0));
        let render = |state: &mut ProductUiState, events| {
            let mut intents = Vec::new();
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    state.show_tasks(
                        ui,
                        &snapshot,
                        environment(),
                        WorkspaceUiStatus::Ready,
                        &mut intents,
                    )
                },
            );
            output.textures_delta.clear();
            (output, intents)
        };
        let click = |state: &mut ProductUiState, position| {
            [true, false]
                .into_iter()
                .flat_map(|pressed| {
                    render(
                        state,
                        vec![
                            egui::Event::PointerMoved(position),
                            egui::Event::PointerButton {
                                pos: position,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ],
                    )
                    .1
                })
                .collect::<Vec<_>>()
        };

        render(&mut state, Vec::new());
        let (initial, _) = render(&mut state, Vec::new());
        let boards = visible_label(&initial, "Все доски").expect("board picker trigger visible");
        let create = visible_label(&initial, "Создать задачу").expect("primary action visible");
        assert!((boards.y - create.y).abs() <= 0.5);
        assert!(click(&mut state, boards).is_empty());
        let (board_popup, _) = render(&mut state, Vec::new());
        let board = visible_label(&board_popup, "Test board").expect("board picker menu item");
        assert_eq!(
            click(&mut state, board),
            vec![ProductIntent::SelectTaskList(Some("list-1".to_owned()))],
        );
        let (after_board, _) = render(&mut state, Vec::new());
        let pending =
            visible_label(&after_board, "Предстоящие").expect("date filter visible in one group");
        let list = visible_label(&after_board, "Список").expect("presentation trigger visible");
        let settings = visible_label(&after_board, "Настроить").expect("options trigger visible");
        assert!(
            list.y > pending.y && settings.y == list.y,
            "menu controls move together to a second row"
        );
        assert_eq!(
            click(&mut state, pending),
            vec![ProductIntent::SetTaskFilter(TaskWorkspaceFilter::Upcoming)],
        );

        assert!(click(&mut state, list).is_empty());
        let (chooser, _) = render(&mut state, Vec::new());
        let columns = visible_label(&chooser, "Колонки").expect("menu choice visible");
        assert!(
            chooser.shapes.iter().any(|entry| match &entry.shape {
                egui::Shape::Text(text) =>
                    text.galley.job.text == "Список"
                        && text
                            .galley
                            .job
                            .sections
                            .iter()
                            .all(|section| section.format.color == palette.accent),
                _ => false,
            }),
            "selected list entry uses accent text on the pale capsule, not black on blue"
        );
        assert_eq!(
            click(&mut state, columns),
            vec![ProductIntent::SetTaskPresentation(
                TaskWorkspacePresentation::Columns
            )]
        );

        assert!(click(&mut state, settings).is_empty());
        let (options, _) = render(&mut state, Vec::new());
        let sort = visible_label(&options, "Название").expect("sort by title visible");
        let delete =
            visible_label(&options, "Удалить выполненные").expect("separate destructive action");
        assert!(delete.y - sort.y >= 28.0);
        let text_style = |label: &str| {
            options
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => {
                        Some((text.pos.x, text.galley.job.sections[0].format.color))
                    }
                    _ => None,
                })
                .unwrap()
        };
        assert!((text_style("Порядок").0 - text_style("Название").0).abs() <= 0.5);
        assert_eq!(text_style("Удалить выполненные").1, palette.overdue);
        assert_eq!(
            click(&mut state, sort),
            vec![ProductIntent::SetTaskSort(TaskSortMode::Title)]
        );
    }

    #[test]
    fn task_date_filter_cells_use_pointing_hand_in_wide_and_compact_layouts() {
        for width in [525.0, 900.0] {
            let context = product_test_context();
            let palette = super::UiPalette::for_theme(egui::Theme::Light);
            let mut state = ProductUiState {
                palette,
                ..ProductUiState::default()
            };
            let snapshot = WorkspaceSnapshot::empty();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 420.0));
            let render = |state: &mut ProductUiState, events| {
                let mut intents = Vec::new();
                let mut output = context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        state.show_tasks(
                            ui,
                            &snapshot,
                            environment(),
                            WorkspaceUiStatus::Ready,
                            &mut intents,
                        )
                    },
                );
                output.textures_delta.clear();
                (output, intents)
            };
            render(&mut state, Vec::new());
            let (before, _) = render(&mut state, Vec::new());
            for label in ["Все", "Сегодня", "Предстоящие", "Просроченные", "Без срока"]
            {
                let point = visible_label(&before, label).expect(label);
                let (hover, _) = render(&mut state, vec![egui::Event::PointerMoved(point)]);
                assert_eq!(
                    hover.platform_output.cursor_icon,
                    egui::CursorIcon::PointingHand,
                    "{label} at {width}pt",
                );
            }
            let point = visible_label(&before, "Сегодня").unwrap();
            render(&mut state, vec![egui::Event::PointerMoved(point)]);
            let click = |pressed| egui::Event::PointerButton {
                pos: point,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            render(&mut state, vec![click(true)]);
            let (_, acted) = render(&mut state, vec![click(false)]);
            assert_eq!(
                acted,
                vec![ProductIntent::SetTaskFilter(TaskWorkspaceFilter::Today)]
            );
        }
    }

    #[test]
    fn compact_task_columns_scroll_and_respect_the_selected_board() {
        let context = product_test_context();
        let mut state = ProductUiState {
            task_presentation: TaskWorkspacePresentation::Columns,
            ..ProductUiState::default()
        };
        let mut snapshot = WorkspaceSnapshot::empty();
        for (index, label) in ["First fixture", "Second fixture", "Third fixture"]
            .into_iter()
            .enumerate()
        {
            let id = format!("board-{index}");
            snapshot.task_lists.push(TaskList {
                id: id.clone(),
                title: format!("Board {index}"),
                updated: None,
            });
            let mut item = task(None, false);
            item.id.clone_from(&id);
            item.task_list_id = id;
            item.title = label.to_owned();
            snapshot.tasks.push(item);
        }

        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(525.0, 420.0));
        let mut time = 0.0;
        let mut render = |state: &mut ProductUiState, events| {
            time += 1.0 / 60.0;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    state.show_tasks(
                        ui,
                        &snapshot,
                        environment(),
                        WorkspaceUiStatus::Ready,
                        &mut Vec::new(),
                    )
                },
            );
            output.textures_delta.clear();
            output
        };
        render(&mut state, Vec::new());
        let before = render(&mut state, Vec::new());
        let first =
            visible_label(&before, "First fixture").expect("first board displayed at 525pt");
        assert!(visible_label(&before, "Third fixture").is_none());
        render(
            &mut state,
            vec![
                egui::Event::PointerMoved(first),
                chrome_wheel(egui::vec2(-820.0, 0.0)),
            ],
        );
        let mut after = render(&mut state, Vec::new());
        for _ in 0..20 {
            after = render(&mut state, Vec::new());
        }
        assert!(
            visible_label(&after, "Third fixture").is_some(),
            "horizontal scroll must reach third board"
        );

        state.selected_task_list_id = Some("board-1".to_owned());
        render(&mut state, Vec::new());
        let filtered = render(&mut state, Vec::new());
        assert!(visible_label(&filtered, "Second fixture").is_some());
        assert!(visible_label(&filtered, "First fixture").is_none());
        assert!(visible_label(&filtered, "Third fixture").is_none());
    }

    #[test]
    fn native_shell_uses_the_google_footer_stroke_for_sidebar_and_header() {
        let context = product_test_context();
        let theme = egui::Theme::Light;
        let palette = super::UiPalette::for_theme(theme);
        context.set_visuals_of(theme, crate::ui_controls::visuals_for_theme(theme));
        context.set_theme(egui::ThemePreference::Light);
        let mut state = ProductUiState::default();
        state.set_demo_mode(true);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(920.0, 620.0));
        let mut draw = || {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    state.show(
                        ui,
                        &WorkspaceSnapshot::empty(),
                        environment(),
                        WorkspaceUiStatus::Demo,
                    );
                },
            );
            output.textures_delta.clear();
            output
        };
        draw();
        let output = draw();
        let lines: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|entry| match &entry.shape {
                egui::Shape::LineSegment { points, stroke } => Some((*points, *stroke)),
                _ => None,
            })
            .collect();
        let expected = crate::ui_controls::shell_divider(palette);
        for (label, class) in [
            ("Google account footer", 0),
            ("sidebar group", 1),
            ("sidebar edge", 2),
            ("workspace titlebar", 3),
        ] {
            let line = lines
                .iter()
                .find(|(points, _)| {
                    let [a, b] = *points;
                    let horizontal = (a.y - b.y).abs() <= 0.1;
                    let vertical = (a.x - b.x).abs() <= 0.1;
                    let width = (a.x - b.x).abs();
                    match class {
                        0 => horizontal && a.y > 540.0 && (180.0..235.0).contains(&width),
                        1 => {
                            horizontal
                                && (95.0..180.0).contains(&a.y)
                                && (180.0..235.0).contains(&width)
                        }
                        2 => vertical && (215.0..260.0).contains(&a.x) && (a.y - b.y).abs() > 575.0,
                        _ => {
                            horizontal
                                && (30.0..65.0).contains(&a.y)
                                && a.x >= 215.0
                                && width > 620.0
                        }
                    }
                })
                .unwrap_or_else(|| panic!("missing visible {label} divider"));
            assert_eq!(line.1, expected, "{label}");
        }
    }

    #[test]
    fn workspace_loading_and_delete_use_the_same_thin_blue_progress_shape() {
        let context = product_test_context();
        context.enable_accesskit();
        let palette = super::UiPalette::for_theme(egui::Theme::Light);
        let mut state = ProductUiState::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(920.0, 620.0));
        let draw = |state: &mut ProductUiState| {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    state.show(
                        ui,
                        &WorkspaceSnapshot::empty(),
                        environment(),
                        WorkspaceUiStatus::Loading,
                    );
                },
            );
            output.textures_delta.clear();
            output
        };
        for (workspace, labels) in [
            (
                ProductWorkspace::Calendar,
                &["Синхронизация календарей и задач", "Загрузка календаря"][..],
            ),
            (
                ProductWorkspace::Tasks,
                &[
                    "Синхронизация календарей и задач",
                    "Загрузка задач",
                    "Удаление выполненных задач",
                ][..],
            ),
        ] {
            state.workspace = workspace;
            state.completed_delete_in_progress = workspace == ProductWorkspace::Tasks;
            draw(&mut state);
            let output = draw(&mut state);
            let count = output.shapes.iter().filter(|entry| matches!(&entry.shape,
                egui::Shape::Path(arc) if arc.points.len() == 24 && (arc.stroke.width - 1.5).abs() < 0.01
                    && matches!(arc.stroke.color, egui::epaint::ColorMode::Solid(color) if color == palette.accent)
            )).count();
            assert_eq!(
                count,
                labels.len(),
                "styled spinner count for {workspace:?}"
            );
            let tree = output
                .platform_output
                .accesskit_update
                .expect("progress targets registered");
            for label in labels {
                assert!(
                    tree.nodes.iter().any(|(_, node)| {
                        node.role() == egui::accesskit::Role::ProgressIndicator
                            && node.label() == Some(*label)
                    }),
                    "{label}"
                );
            }
        }
    }

    #[test]
    fn task_title_has_no_duplicate_tooltip_but_ellipsis_keeps_its_label() {
        let context = product_test_context();
        context.enable_accesskit();
        context.all_styles_mut(|style| {
            style.interaction.tooltip_delay = 0.0;
            style.interaction.show_tooltips_only_when_still = false;
        });
        let mut state = ProductUiState::default();
        let mut snapshot = WorkspaceSnapshot::empty();
        let mut item = task(None, false);
        item.title = "Tooltip fixture".to_owned();
        snapshot.task_lists.push(TaskList {
            id: item.task_list_id.clone(),
            title: "Work".to_owned(),
            updated: None,
        });
        snapshot.tasks.push(item);
        let mut time = 0.0;
        let mut draw = |events| {
            time += 0.2;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(920.0, 620.0),
                    )),
                    events,
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    state.show_tasks(
                        ui,
                        &snapshot,
                        environment(),
                        WorkspaceUiStatus::Ready,
                        &mut Vec::new(),
                    )
                },
            );
            output.textures_delta.clear();
            output
        };
        draw(Vec::new());
        let shown = draw(Vec::new());
        let title = visible_label(&shown, "Tooltip fixture").expect("task in list");
        let tree = shown
            .platform_output
            .accesskit_update
            .expect("task controls exposed");
        let icon = tree
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some("Действия задачи: Tooltip fixture"))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("ellipsis retains an accessible name");
        let icon = egui::pos2(
            ((icon.x0 + icon.x1) / 2.0) as f32,
            ((icon.y0 + icon.y1) / 2.0) as f32,
        );
        draw(vec![egui::Event::PointerMoved(title)]);
        let hover = draw(Vec::new());
        let matches = hover
            .shapes
            .iter()
            .filter(|entry| {
                matches!(&entry.shape,
                    egui::Shape::Text(text) if text.galley.job.text == "Tooltip fixture"
                )
            })
            .count();
        assert_eq!(
            matches, 1,
            "task title must not be repeated in a hover label"
        );
        draw(vec![egui::Event::PointerMoved(icon)]);
        let hover = draw(Vec::new());
        assert!(
            visible_label(&hover, "Действия задачи").is_some(),
            "icon-only control keeps its tooltip"
        );
    }

    #[test]
    fn task_controls_keep_the_pointing_hand_even_inside_a_draggable_board() {
        let context = product_test_context();
        let mut state = ProductUiState {
            workspace: ProductWorkspace::Tasks,
            task_presentation: TaskWorkspacePresentation::Columns,
            ..ProductUiState::default()
        };
        let mut snapshot = WorkspaceSnapshot::empty();
        let mut item = task(None, false);
        item.title = "Fixture pointer".to_owned();
        snapshot.task_lists.push(TaskList {
            id: item.task_list_id.clone(),
            title: "Fixture board".to_owned(),
            updated: None,
        });
        snapshot.tasks.push(item);
        let mut render = |events| {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(920.0, 620.0),
                    )),
                    events,
                    ..egui::RawInput::default()
                },
                |ui| {
                    state.show(ui, &snapshot, environment(), WorkspaceUiStatus::Ready);
                },
            );
            output.textures_delta.clear();
            output
        };
        render(Vec::new());
        let shown = render(Vec::new());
        for label in [
            "Все",
            "Настроить",
            "Колонки",
            "Добавить задачу",
            "Fixture pointer",
        ] {
            let pos = visible_label(&shown, label).unwrap_or_else(|| panic!("No {label}"));
            let hovered = render(vec![egui::Event::PointerMoved(pos)]);
            assert_eq!(
                hovered.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand,
                "{label}"
            );
        }
        let title = visible_label(&shown, "Fixture pointer").unwrap();
        let check = shown
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Circle(circle)
                    if (circle.radius - 6.0).abs() < 0.1
                        && (circle.center.y - title.y).abs() < 5.0
                        && circle.center.x < title.x =>
                {
                    Some(circle.center)
                }
                _ => None,
            })
            .expect("task completion button");
        // A board title also appears in the sidebar; measure the column copy.
        let board_text = shown
            .shapes
            .iter()
            .find_map(|entry| match &entry.shape {
                egui::Shape::Text(text)
                    if text.galley.job.text == "Fixture board" && text.pos.x > 230.0 =>
                {
                    Some(text.pos + text.galley.size() / 2.0)
                }
                _ => None,
            })
            .expect("column heading");
        let add_text = visible_label(&shown, "Добавить задачу").expect("column Add");
        let emblem = shown
            .shapes
            .iter()
            .find_map(|entry| match &entry.shape {
                egui::Shape::Rect(rect)
                    if rect.stroke.color == super::board_source_color("list-1")
                        && rect.rect.width() < 15.0
                        && (rect.rect.center().y - board_text.y).abs() <= 3.0
                        && rect.rect.center().x < board_text.x =>
                {
                    Some(rect.rect.center())
                }
                _ => None,
            })
            .expect("column emblem");
        let add_mark = shown
            .shapes
            .iter()
            .find_map(|entry| match &entry.shape {
                egui::Shape::LineSegment {
                    points: [a, b],
                    stroke,
                } if stroke.color == environment().palette.accent
                    && (a.y - b.y).abs() <= 0.1
                    && (a.y - add_text.y).abs() <= 2.0
                    && (a.x - b.x).abs() > 6.0
                    && (a.x - b.x).abs() < 9.0
                    && a.x < add_text.x =>
                {
                    Some((a.x + b.x) / 2.0)
                }
                _ => None,
            })
            .expect("Add plus line");
        assert!(
            (emblem.x - check.x).abs() <= 0.5 && (add_mark - check.x).abs() <= 0.5,
            "leading rail: board={} add={add_mark} task={}",
            emblem.x,
            check.x,
        );
        let create = visible_label(&shown, "Создать задачу").expect("task toolbar Create");
        let filter = visible_label(&shown, "Все").expect("task filter row");
        assert!(
            (34.0..=41.0).contains(&(filter.y - create.y)),
            "compact toolbar geometry"
        );
        let board_width = crate::task_policy::board_column_width(888.0, 1) as f32;
        let menu = check + egui::vec2(board_width - 26.0 - 24.0, 0.0);
        for pos in [check, menu] {
            let hovered = render(vec![egui::Event::PointerMoved(pos)]);
            assert_eq!(
                hovered.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand,
                "{pos:?}"
            );
        }
    }

    #[test]
    fn compact_search_preserves_text_cursor_and_clear_target() {
        let context = product_test_context();
        let palette = super::UiPalette::for_theme(egui::Theme::Light);
        let mut query = "Тест".to_owned();
        let mut render = |events| {
            let mut hit = egui::Rect::NOTHING;
            let mut cleared = false;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(280.0, 110.0),
                    )),
                    events,
                    ..egui::RawInput::default()
                },
                |ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (field, did_clear) =
                            super::toolbar_search_field(ui, 124.0, &mut query, "Поиск", palette);
                        hit = field.rect;
                        cleared = did_clear;
                    });
                },
            );
            output.textures_delta.clear();
            (hit, cleared, output.platform_output.cursor_icon)
        };
        render(Vec::new());
        let (field, _, _) = render(Vec::new());
        assert_eq!(field.width(), 62.0);
        let clear = field.right_center() + egui::vec2(15.0, 0.0);
        assert_eq!(
            render(vec![egui::Event::PointerMoved(field.center())]).2,
            egui::CursorIcon::Text
        );
        assert_eq!(
            render(vec![egui::Event::PointerMoved(clear)]).2,
            egui::CursorIcon::PointingHand
        );
        let mut cleared = false;
        for pressed in [true, false] {
            cleared |= render(vec![egui::Event::PointerButton {
                pos: clear,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }])
            .1;
        }
        assert!(cleared);
        assert!(query.is_empty());
    }

    #[test]
    fn search_placeholder_and_entered_text_align_to_the_edit_field_center() {
        let context = product_test_context();
        let palette = super::UiPalette::for_theme(egui::Theme::Light);
        for (initial, label) in [("", "Поиск событий"), ("Конференция", "Конференция")]
        {
            let mut query = initial.to_owned();
            let mut rect = egui::Rect::NOTHING;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(280.0, 110.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        rect = super::toolbar_search_field(
                            ui,
                            204.0,
                            &mut query,
                            "Поиск событий",
                            palette,
                        )
                        .0
                        .rect;
                    });
                },
            );
            output.textures_delta.clear();
            let center = visible_label(&output, label).expect("search renders this text");
            assert!(
                (rect.center().y - center.y).abs() <= 1.0,
                "{label}: field {rect:?}, text {center:?}"
            );
        }
    }

    #[test]
    fn divided_task_list_centers_title_and_buttons_between_rules() {
        let context = product_test_context();
        let env = environment();
        let mut row = task(None, false);
        row.title = "Одна строка".to_owned();
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 150.0),
                )),
                ..Default::default()
            },
            |ui| {
                ui.separator();
                super::show_workspace_task_row(ui, &row, false, env, None, &mut Vec::new());
                ui.separator();
            },
        );
        output.textures_delta.clear();
        let rules: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|clip| match &clip.shape {
                egui::Shape::LineSegment { points, .. }
                    if (points[1].x - points[0].x).abs() > 200.0 =>
                {
                    Some(points[0].y)
                }
                _ => None,
            })
            .collect();
        assert_eq!(rules.len(), 2);
        let y = (rules[0] + rules[1]) / 2.0;
        let title = visible_label(&output, &row.title).expect("task title is visible");
        let circle = output
            .shapes
            .iter()
            .find_map(|clip| match &clip.shape {
                egui::Shape::Circle(circle) if (circle.radius - 6.0).abs() < 0.1 => {
                    Some(circle.center)
                }
                _ => None,
            })
            .expect("task completion is visible");
        assert!(
            (title.y - y).abs() <= 1.0,
            "title y = {}, row center = {y}",
            title.y
        );
        assert!(
            (circle.y - y).abs() <= 1.0,
            "button y = {}, row center = {y}",
            circle.y
        );
    }

    #[test]
    fn settings_sheet_paints_opaque_surface_at_open_in_both_themes() {
        fn has_sheet(shape: &egui::Shape, color: egui::Color32, center: egui::Pos2) -> bool {
            match shape {
                egui::Shape::Vec(children) => {
                    children.iter().any(|child| has_sheet(child, color, center))
                }
                egui::Shape::Rect(shape) => {
                    shape.fill == color
                        && shape.fill.a() == 255
                        && shape.rect.width() > 610.0
                        && shape.rect.height() > 440.0
                        && shape.rect.contains(center)
                }
                _ => false,
            }
        }
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let context = product_test_context();
            context.set_theme(theme);
            let mut state = ProductUiState::default();
            state.set_theme(theme);
            let palette = state.palette();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(920.0, 670.0));
            let draw = || egui::RawInput {
                screen_rect: Some(screen),
                time: Some(0.0),
                ..Default::default()
            };
            for _ in 0..2 {
                let mut sizing = context.run_ui(draw(), |ui| {
                    state.show_settings_sheet(ui.ctx(), environment(), &mut Vec::new());
                });
                sizing.textures_delta.clear();
            }
            let mut output = context.run_ui(draw(), |ui| {
                state.show_settings_sheet(ui.ctx(), environment(), &mut Vec::new());
            });
            output.textures_delta.clear();
            assert!(
                output.shapes.iter().any(|entry| has_sheet(
                    &entry.shape,
                    palette.surface,
                    screen.center()
                )),
                "settings outer surface is not faded in {theme:?}"
            );
        }
    }

    #[test]
    fn disabled_prominent_action_paints_legible_ink_and_rejects_click() {
        let context = product_test_context();
        let palette = super::UiPalette::for_theme(egui::Theme::Light);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(270.0, 130.0));
        let button_rect = std::cell::Cell::new(egui::Rect::NOTHING);
        let clicked = std::cell::Cell::new(false);
        let run = |events| {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let response = super::icon_text_button(
                        ui,
                        palette,
                        super::Icon::Plus,
                        "Создать задачу",
                        true,
                        false,
                    );
                    button_rect.set(response.rect);
                    clicked.set(clicked.get() || response.clicked());
                },
            );
            output.textures_delta.clear();
            output
        };
        let output = run(Vec::new());
        assert!(output.shapes.iter().any(|entry| {
            match &entry.shape {
                egui::Shape::Text(text) if text.galley.job.text == "Создать задачу" => {
                    text.galley
                        .job
                        .sections
                        .iter()
                        .any(|section| section.format.color == palette.text_secondary)
                }
                _ => false,
            }
        }));
        let pos = button_rect.get().center();
        for pressed in [true, false] {
            let _ = run(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        assert!(!clicked.get());
    }

    #[test]
    fn narrow_task_row_wraps_title_away_from_actions_and_places_date_below() {
        let context = product_test_context();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(270.0, 190.0));
        let mut item = task(Some("2026-12-10"), false);
        item.title = "Длинное название задачи из нескольких слов для проверки тесной доски и даты"
            .to_owned();
        let environment = environment();
        let due_label = task_due_label(&item, environment);
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                super::show_workspace_task_row(ui, &item, true, environment, None, &mut Vec::new());
            },
        );
        output.textures_delta.clear();
        let find = |label: &str| {
            output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => Some((
                        egui::Rect::from_min_size(text.pos, text.galley.size()),
                        text.galley.rows.len(),
                    )),
                    _ => None,
                })
        };
        let (title, rows) = find(&item.title).expect("task title painted");
        let (due, _) = find(&due_label).expect("due date painted");
        assert!((2..=3).contains(&rows));
        assert!(
            title.right() < screen.right() - 52.0,
            "title must stay out of both action controls"
        );
        assert!(
            due.top() > title.bottom(),
            "date chip must not overlay the title"
        );
    }

    fn environment() -> ProductUiEnvironment {
        ProductUiEnvironment {
            now: Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap(),
            time_zone: "Europe/Moscow".parse::<Tz>().unwrap(),
            first_weekday: 2,
            appearance: AppearancePreference::System,
            calendar_week_start: CalendarWeekStart::Monday,
            palette: super::UiPalette::for_theme(egui::Theme::Light),
            external_services_enabled: true,
        }
    }

    #[test]
    fn bundled_support_qr_and_logo_images_decode() {
        for asset in super::SupportImage::ALL {
            let decoded = image::load_from_memory(asset.bytes()).unwrap();
            assert!(decoded.width() > 0);
            assert!(decoded.height() > 0);
        }
    }

    fn run_shortcut_frame(
        context: &egui::Context,
        state: &mut ProductUiState,
        events: Vec<egui::Event>,
    ) -> Vec<ProductIntent> {
        let snapshot = WorkspaceSnapshot::empty();
        let mut intents = Vec::new();
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 1000.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                intents = state.show(ui, &snapshot, environment(), WorkspaceUiStatus::Ready);
            },
        );
        output.textures_delta.clear();
        intents
    }

    fn run_settings_frame(
        context: &egui::Context,
        state: &mut ProductUiState,
        events: Vec<egui::Event>,
        intents: &mut Vec<ProductIntent>,
    ) -> super::SettingsControlRects {
        run_settings_frame_with_environment(context, state, environment(), events, intents)
    }

    fn run_settings_frame_with_environment(
        context: &egui::Context,
        state: &mut ProductUiState,
        environment: ProductUiEnvironment,
        events: Vec<egui::Event>,
        intents: &mut Vec<ProductIntent>,
    ) -> super::SettingsControlRects {
        let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 1800.0));
        let mut controls = super::SettingsControlRects::default();
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(screen_rect),
                events,
                ..Default::default()
            },
            |ui| {
                controls = state.show_settings_contents(ui, environment, intents, true);
            },
        );
        output.textures_delta.clear();
        controls
    }

    fn click_settings_control(
        context: &egui::Context,
        state: &mut ProductUiState,
        intents: &mut Vec<ProductIntent>,
        rect: impl FnOnce(super::SettingsControlRects) -> egui::Rect,
    ) {
        // The empty frame registers the new layout before the pointer click.
        let position = rect(run_settings_frame(context, state, Vec::new(), intents)).center();
        for pressed in [true, false] {
            run_settings_frame(
                context,
                state,
                vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                intents,
            );
        }
    }

    fn click_settings_control_with_environment(
        context: &egui::Context,
        state: &mut ProductUiState,
        environment: ProductUiEnvironment,
        intents: &mut Vec<ProductIntent>,
        rect: impl FnOnce(super::SettingsControlRects) -> egui::Rect,
    ) {
        let position = rect(run_settings_frame_with_environment(
            context,
            state,
            environment,
            Vec::new(),
            intents,
        ))
        .center();
        for pressed in [true, false] {
            run_settings_frame_with_environment(
                context,
                state,
                environment,
                vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                intents,
            );
        }
    }

    fn run_onboarding_frame(
        context: &egui::Context,
        state: &mut ProductUiState,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
        events: Vec<egui::Event>,
    ) -> Vec<ProductIntent> {
        let mut intents = Vec::new();
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 1000.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                intents = state.show(ui, &WorkspaceSnapshot::empty(), environment, status);
            },
        );
        output.textures_delta.clear();
        intents
    }

    fn click_onboarding_control(
        context: &egui::Context,
        state: &mut ProductUiState,
        environment: ProductUiEnvironment,
        status: WorkspaceUiStatus,
        rect: impl FnOnce(&ProductUiState) -> egui::Rect,
    ) -> Vec<ProductIntent> {
        run_onboarding_frame(context, state, environment, status, Vec::new());
        let position = rect(state).center();
        let mut intents = Vec::new();
        for pressed in [true, false] {
            intents.extend(run_onboarding_frame(
                context,
                state,
                environment,
                status,
                vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            ));
        }
        intents
    }

    fn click_support_control(
        context: &egui::Context,
        state: &mut ProductUiState,
        intents: &mut Vec<ProductIntent>,
        label: &str,
    ) {
        let render = |state: &mut ProductUiState, intents: &mut Vec<ProductIntent>, events| {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(740.0, 620.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| state.show_settings_sheet(ui.ctx(), environment(), intents),
            );
            output.textures_delta.clear();
            output
        };
        render(state, intents, Vec::new());
        let shown = render(state, intents, Vec::new());
        let position = visible_label(&shown, label).expect("support control visible");
        for pressed in [true, false] {
            render(
                state,
                intents,
                vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
    }

    fn key_press(key: egui::Key, modifiers: egui::Modifiers, repeat: bool) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat,
            modifiers,
        }
    }

    fn task(due: Option<&str>, completed: bool) -> GoogleTask {
        GoogleTask {
            id: "task-1".to_owned(),
            task_list_id: "list-1".to_owned(),
            title: "Synthetic task".to_owned(),
            notes: None,
            due: due.map(|value| value.parse::<DateOnly>().unwrap()),
            completed,
            deleted: false,
            updated: None,
            position: None,
            parent: None,
        }
    }

    #[test]
    fn navigation_uses_local_day_week_and_month_policies() {
        let environment = environment();
        let mut state = ProductUiState::default();
        assert_eq!(state.workspace(), ProductWorkspace::Calendar);
        let initial = state.calendar_cursor(environment);

        assert!(state.navigate_calendar(1, environment));
        assert_eq!(
            state
                .calendar_cursor(environment)
                .with_timezone(&environment.time_zone)
                .format("%Y-%m-%d")
                .to_string(),
            "2026-12-16"
        );
        state.set_calendar_mode(CalendarPresentationMode::Day);
        assert!(state.navigate_calendar(-1, environment));
        assert_eq!(
            state
                .calendar_cursor(environment)
                .with_timezone(&environment.time_zone)
                .format("%Y-%m-%d")
                .to_string(),
            "2026-12-15"
        );
        state.set_calendar_mode(CalendarPresentationMode::Month);
        state.go_to_today(environment);
        assert!(state.navigate_calendar(1, environment));
        assert_eq!(
            state
                .calendar_cursor(environment)
                .with_timezone(&environment.time_zone)
                .format("%Y-%m-%d")
                .to_string(),
            "2027-01-01"
        );
        assert_ne!(initial, state.calendar_cursor(environment));
    }

    #[test]
    fn task_due_labels_keep_date_only_semantics_and_completed_tasks_first() {
        let environment = environment();
        assert_eq!(
            task_due_label(&task(Some("2026-12-08"), false), environment),
            "Просрочено"
        );
        assert_eq!(
            task_due_label(&task(Some("2026-12-09"), false), environment),
            "Сегодня"
        );
        assert_eq!(
            task_due_label(&task(Some("2026-12-10"), false), environment),
            "Завтра"
        );
        assert_eq!(
            task_due_label(&task(Some("2026-12-08"), true), environment),
            "Готово"
        );
        assert_eq!(task_due_label(&task(None, false), environment), "Без срока");
    }

    #[test]
    fn favorite_state_restores_replaces_and_toggles_local_task_ids() {
        let mut state = ProductUiState::default();
        state.restore_favorite_task_ids(HashSet::from(["task-1".to_owned()]));
        assert!(state.is_task_favorite("task-1"));

        state.restore_favorite_task_ids(HashSet::new());
        assert!(!state.is_task_favorite("task-1"));
        state.set_task_favorite("task-1", true);
        assert!(state.is_task_favorite("task-1"));
        state.set_task_favorite("task-1", false);
        assert!(!state.is_task_favorite("task-1"));
    }

    #[test]
    fn task_ellipsis_opens_actions_and_only_dragging_the_title_reorders() {
        let context = product_test_context();
        let mut first = task(None, false);
        first.title = "Первая задача".to_owned();
        let mut second = first.clone();
        second.id = "task-2".to_owned();
        second.title = "Вторая задача".to_owned();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(350.0, 330.0));
        let render = |events| {
            let mut intents = Vec::new();
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    for (visual_index, item) in [&first, &second].into_iter().enumerate() {
                        super::show_task_row_with_drag(
                            ui,
                            item,
                            visual_index,
                            false,
                            environment(),
                            TaskSortMode::Manual,
                            false,
                            &mut intents,
                        );
                    }
                },
            );
            output.textures_delta.clear();
            (output, intents)
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let click = |pos| {
            render(vec![egui::Event::PointerMoved(pos), button(pos, true)]);
            render(vec![button(pos, false)])
        };
        render(Vec::new());
        let shown = render(Vec::new()).0;
        let title = visible_label(&shown, &first.title).unwrap();
        let second_pos = visible_label(&shown, &second.title).unwrap();
        let ellipsis = egui::pos2(screen.right() - 12.0, title.y);
        assert!(click(ellipsis).1.is_empty());
        let settle = render(Vec::new()).0;
        let favorite = visible_label(&settle, "В избранное").expect("⋯ opens the actual menu");
        assert!(visible_label(&settle, "Редактировать").is_some());
        assert!(visible_label(&settle, "Удалить").is_some());
        assert!(egui::DragAndDrop::payload::<TaskDragPayload>(&context).is_none());
        assert_eq!(
            click(favorite).1,
            [ProductIntent::SetTaskFavorite {
                identity: first.selection_identity(),
                favorite: true,
            }]
        );

        for (label, expected) in [
            (
                "Редактировать",
                ProductIntent::EditTask(first.selection_identity()),
            ),
            (
                "Удалить",
                ProductIntent::RequestTaskDeletion(first.selection_identity()),
            ),
        ] {
            render(Vec::new());
            click(ellipsis);
            let menu = render(Vec::new()).0;
            let item = visible_label(&menu, label).unwrap();
            assert_eq!(click(item).1, [expected]);
        }
        render(Vec::new());
        let moved_over_first = title + egui::vec2(9.0, 0.0);
        render(vec![
            egui::Event::PointerMoved(second_pos),
            button(second_pos, true),
        ]);
        let (dragging, actions) = render(vec![egui::Event::PointerMoved(moved_over_first)]);
        assert!(actions.is_empty());
        assert_eq!(
            dragging.platform_output.cursor_icon,
            egui::CursorIcon::Grabbing
        );
        assert!(egui::DragAndDrop::payload::<TaskDragPayload>(&context).is_some());
        assert_eq!(
            render(vec![button(moved_over_first, false)]).1,
            [ProductIntent::ReorderTaskBefore {
                identity: second.selection_identity(),
                before: first.selection_identity(),
            }]
        );
    }

    #[test]
    fn task_date_preference_applies_on_first_render_and_drag_in_both_presentations() {
        let fixtures = [
            ("later", "Поздний срок", Some("2026-12-11"), "001"),
            ("today-first", "Сегодня первая", Some("2026-12-09"), "002"),
            ("today-second", "Сегодня вторая", Some("2026-12-09"), "003"),
            ("none-first", "Без даты первая", None, "004"),
            ("none-second", "Без даты вторая", None, "005"),
            (
                "later-second",
                "Поздний срок второй",
                Some("2026-12-11"),
                "006",
            ),
        ];
        let mut snapshot = WorkspaceSnapshot::empty();
        for (id, title, due, position) in fixtures {
            let mut item = task(due, false);
            item.id = id.to_owned();
            item.title = title.to_owned();
            item.position = Some(position.to_owned());
            snapshot.tasks.push(item);
        }
        let board_id = snapshot.tasks[0].task_list_id.clone();
        snapshot.task_lists.push(TaskList {
            id: board_id.clone(),
            title: "Тестовый список".to_owned(),
            updated: None,
        });
        for (presentation, select_board, legacy_manual) in [
            (TaskWorkspacePresentation::List, false, true),
            (TaskWorkspacePresentation::List, true, true),
            (TaskWorkspacePresentation::Columns, false, true),
            (TaskWorkspacePresentation::Columns, true, true),
            (TaskWorkspacePresentation::List, true, false),
            (TaskWorkspacePresentation::Columns, false, false),
        ] {
            let context = product_test_context();
            // The profile explicitly displays Date but may retain legacy/manual
            // board settings from an earlier installation.
            let preference: crate::task_preferences::TaskWorkspacePreferences = if legacy_manual {
                serde_json::from_value(serde_json::json!({
                    "sortModes": { (board_id.clone()): "manual" },
                    "allTasksSortMode": "date",
                    "presentation": presentation,
                }))
                .unwrap()
            } else {
                let mut preference = crate::task_preferences::TaskWorkspacePreferences::default();
                preference.set_presentation(presentation);
                preference
            };
            let mut state = ProductUiState::default();
            state.restore_task_preferences(preference);
            state.select_workspace(ProductWorkspace::Tasks);
            if select_board {
                state.select_task_list(Some(board_id.clone()));
            }
            assert_eq!(state.task_sort(), TaskSortMode::Date);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(970.0, 720.0));
            let render = |state: &mut ProductUiState, snapshot: &WorkspaceSnapshot, events| {
                let mut intents = Vec::new();
                let mut output = context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        intents = state.show(ui, snapshot, environment(), WorkspaceUiStatus::Ready);
                    },
                );
                output.textures_delta.clear();
                (output, intents)
            };
            render(&mut state, &snapshot, Vec::new());
            let initial = render(&mut state, &snapshot, Vec::new()).0;
            let row = |index: usize| visible_label(&initial, &snapshot.tasks[index].title).unwrap();
            assert!(
                row(1).y < row(2).y
                    && row(2).y < row(0).y
                    && row(0).y < row(5).y
                    && row(5).y < row(3).y
                    && row(3).y < row(4).y,
                "Date mode must apply before a settings click: {presentation:?}/{select_board}"
            );
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let drag = |state: &mut ProductUiState, from: usize, to: usize| {
                let start = row(from);
                let end = row(to);
                assert!(
                    render(
                        state,
                        &snapshot,
                        vec![egui::Event::PointerMoved(start), button(start, true)]
                    )
                    .1
                    .is_empty()
                );
                assert!(
                    render(state, &snapshot, vec![egui::Event::PointerMoved(end)])
                        .1
                        .is_empty()
                );
                render(state, &snapshot, vec![button(end, false)]).1
            };
            for (from, to) in [(2, 1), (4, 3), (5, 0)] {
                assert_eq!(
                    drag(&mut state, from, to),
                    [ProductIntent::ReorderTaskBefore {
                        identity: snapshot.tasks[from].selection_identity(),
                        before: snapshot.tasks[to].selection_identity(),
                    }],
                    "Same-date drag: {presentation:?}/{select_board}"
                );
                assert_eq!(state.task_sort(), TaskSortMode::Date);
            }
            for (from, to) in [(1, 2), (3, 4), (0, 5)] {
                assert_eq!(
                    drag(&mut state, from, to),
                    [ProductIntent::ReorderTaskAfter {
                        identity: snapshot.tasks[from].selection_identity(),
                        after: snapshot.tasks[to].selection_identity(),
                    }],
                    "Moving an item onto the adjacent lower item must change order: {presentation:?}/{select_board}"
                );
            }
            assert!(
                drag(&mut state, 2, 0).is_empty(),
                "Cross-date drag must not reorder"
            );
            assert!(
                drag(&mut state, 2, 3).is_empty(),
                "Dated/undated drag must not reorder"
            );
            let mut verified = snapshot.clone();
            verified.tasks[2].position = Some("0015".to_owned());
            verified.tasks[4].position = Some("0035".to_owned());
            verified.tasks[5].position = Some("0005".to_owned());
            let updated = render(&mut state, &verified, Vec::new()).0;
            let row = |index: usize| visible_label(&updated, &snapshot.tasks[index].title).unwrap();
            assert!(
                row(2).y < row(1).y
                    && row(1).y < row(5).y
                    && row(5).y < row(0).y
                    && row(0).y < row(4).y
                    && row(4).y < row(3).y
            );
            assert_eq!(state.task_sort(), TaskSortMode::Date);
        }
    }

    #[test]
    fn dragging_to_empty_board_moves_once_without_recoloring_the_boards() {
        let context = product_test_context();
        let mut state = ProductUiState {
            workspace: ProductWorkspace::Tasks,
            task_presentation: TaskWorkspacePresentation::Columns,
            ..ProductUiState::default()
        };
        let mut row = task(None, false);
        row.title = "Задача для переноса".to_owned();
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.task_lists.extend([
            TaskList {
                id: row.task_list_id.clone(),
                title: "Исходная доска".to_owned(),
                updated: None,
            },
            TaskList {
                id: "drop-target".to_owned(),
                title: "Доска назначения".to_owned(),
                updated: None,
            },
        ]);
        snapshot.tasks.push(row.clone());
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(970.0, 620.0));
        let render = |state: &mut ProductUiState, events| {
            let mut intents = Vec::new();
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    intents = state.show(ui, &snapshot, environment(), WorkspaceUiStatus::Ready);
                },
            );
            output.textures_delta.clear();
            (output, intents)
        };
        render(&mut state, Vec::new());
        let base = render(&mut state, Vec::new()).0;
        let from = visible_label(&base, &row.title).expect("source row");
        // Use the board header inside the content card, not the sidebar name.
        let to_header = base
            .shapes
            .iter()
            .filter_map(|clip| match &clip.shape {
                egui::Shape::Text(text) if text.galley.job.text == "Доска назначения" =>
                {
                    let p = text.pos + text.galley.size() / 2.0;
                    (p.x > 260.0).then_some(p)
                }
                _ => None,
            })
            .next()
            .unwrap();
        let to = to_header + egui::vec2(0.0, 120.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        render(
            &mut state,
            vec![egui::Event::PointerMoved(from), button(from, true)],
        );
        render(&mut state, vec![egui::Event::PointerMoved(to)]);
        let (dragging, intents) = render(&mut state, Vec::new());
        assert!(intents.is_empty());
        for rect in dragging.shapes.iter().filter_map(|clip| match &clip.shape {
            egui::Shape::Rect(rect) if rect.rect.width() > 270.0 && rect.rect.height() > 320.0 => {
                Some(rect)
            }
            _ => None,
        }) {
            assert!(
                rect.fill == egui::Color32::TRANSPARENT
                    || rect.fill == environment().palette.surface
                    || rect.fill == environment().palette.canvas,
                "dragging should not grey out the board: {:?}",
                rect.fill
            );
        }
        let (_, actions) = render(&mut state, vec![button(to, false)]);
        assert_eq!(
            actions,
            [ProductIntent::MoveTaskToBoard {
                identity: row.selection_identity(),
                destination_task_list_id: "drop-target".to_owned(),
            }]
        );
    }

    #[test]
    fn new_task_accepts_typing_without_a_click_and_can_choose_another_board() {
        use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, vec2};
        let context = product_test_context();
        let mut state = ProductUiState::default();
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.task_lists = [("one", "Первый список"), ("two", "Второй список")]
            .into_iter()
            .map(|(id, title)| TaskList {
                id: id.into(),
                title: title.into(),
                updated: None,
            })
            .collect();
        let render = |state: &mut ProductUiState, events| {
            let mut intents = Vec::new();
            let mut output = context.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(760.0, 620.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    state.show_task_editor(
                        ui.ctx(),
                        &snapshot,
                        environment(),
                        WorkspaceUiStatus::Ready,
                        &mut intents,
                    )
                },
            );
            output.textures_delta.clear();
            assert!(
                intents.is_empty(),
                "input must not submit an unfinished task"
            );
            output
        };
        let click = |state: &mut ProductUiState, pos| {
            let _ = render(
                state,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
            render(
                state,
                vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                }],
            )
        };
        state.create_task(&snapshot);
        let _ = render(&mut state, vec![]);
        let typed = render(&mut state, vec![Event::Text("Задача без клика".into())]);
        assert_eq!(
            state.task_editor.as_ref().unwrap().title,
            "Задача без клика"
        );
        let trigger = visible_label(&typed, "Первый список").expect("current list trigger");
        let _ = click(&mut state, trigger);
        let open = render(&mut state, vec![]);
        let choice = visible_label(&open, "Второй список").expect("popup visible above the modal");
        let _ = click(&mut state, choice);
        assert_eq!(
            state.task_editor.as_ref().unwrap().task_list_id.as_deref(),
            Some("two")
        );
        assert_eq!(
            state.task_editor.as_ref().unwrap().title,
            "Задача без клика"
        );
        let closed = render(&mut state, vec![]);
        let notes = visible_label(&closed, "Необязательно").expect("notes input visible");
        let _ = click(&mut state, notes);
        let _ = render(&mut state, vec![Event::Text("Заметка".into())]);
        let _ = render(&mut state, vec![modal_return_key()]);
        let draft = state.task_editor.as_ref().unwrap();
        assert_eq!(
            draft.title, "Задача без клика",
            "autofocus must not steal focus again"
        );
        assert_eq!(draft.notes, "Заметка\n");
    }

    fn modal_return_key() -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: Some(egui::Key::Enter),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn modal_titles_receive_first_typing_and_return_submits_once() {
        let mut snapshot = WorkspaceSnapshot::empty();
        let list = TaskList {
            id: "board-1".into(),
            title: "Работа".into(),
            updated: None,
        };
        snapshot.task_lists.push(list.clone());
        let mut task = task(None, false);
        task.task_list_id = list.id.clone();
        snapshot.tasks.push(task.clone());
        let calendar = CalendarInfo {
            id: "calendar-1".into(),
            title: "Работа".into(),
            access_role: "writer".into(),
            time_zone_id: Some("Europe/Moscow".into()),
            color_hex: None,
            default_reminders: Some(Vec::new()),
        };
        snapshot.calendars.push(calendar.clone());
        let event = CalendarEvent::from_api_json(
            r#"{"id":"event-1","summary":"Встреча","start":{"dateTime":"2026-03-19T16:00:00+03:00"},"end":{"dateTime":"2026-03-19T17:00:00+03:00"}}"#,
            &calendar.id,
        )
        .unwrap();
        for case in 0..6 {
            let context = product_test_context();
            let mut state = ProductUiState::default();
            match case {
                0 => state.create_task_list(),
                1 => state.edit_task_list(&list),
                2 => state.create_task(&snapshot),
                3 => state.edit_task(&task),
                4 => state.create_event(&snapshot, environment()),
                _ => {
                    assert!(state.edit_event_with_reminder(&event, &calendar, chrono_tz::UTC, None))
                }
            }
            let mut frame = |events| {
                let mut intents = Vec::new();
                let mut output = context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(342.0, 420.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ui| match case {
                        0 | 1 => state.show_task_list_editor(
                            ui.ctx(),
                            &snapshot,
                            WorkspaceUiStatus::Ready,
                            &mut intents,
                        ),
                        2 | 3 => state.show_task_editor(
                            ui.ctx(),
                            &snapshot,
                            environment(),
                            WorkspaceUiStatus::Ready,
                            &mut intents,
                        ),
                        _ => state.show_event_editor(
                            ui.ctx(),
                            &snapshot,
                            environment(),
                            WorkspaceUiStatus::Ready,
                            &mut intents,
                        ),
                    },
                );
                output.textures_delta.clear();
                intents
            };
            assert!(frame(vec![]).is_empty());
            assert!(frame(vec![egui::Event::Text("Текст".into())]).is_empty());
            let actions = frame(vec![modal_return_key()]);
            let title = match actions.as_slice() {
                [
                    ProductIntent::SaveTaskList {
                        task_list,
                        identity,
                    },
                ] if case <= 1 => {
                    assert_eq!(identity.is_some(), case == 1);
                    &task_list.title
                }
                [ProductIntent::SaveTask { task, identity, .. }] if (2..=3).contains(&case) => {
                    assert_eq!(identity.is_some(), case == 3);
                    &task.title
                }
                [
                    ProductIntent::SaveEvent {
                        event, identity, ..
                    },
                ] if case >= 4 => {
                    assert_eq!(identity.is_some(), case == 5);
                    &event.summary
                }
                _ => panic!("form {case} did not emit exactly one typed save"),
            };
            assert!(title.contains("Текст"), "form {case} missed the first text");
            assert!(
                frame(vec![modal_return_key()]).is_empty(),
                "no duplicate write"
            );
        }
    }

    #[test]
    fn delete_from_task_menu_requires_confirmation_and_cancel_closes_in_place() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        let row = task(None, false);
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.tasks.push(row.clone());
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 620.0));
        let render = |state: &mut ProductUiState, events| {
            let mut intents = Vec::new();
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    state.show_task_editor(
                        ui.ctx(),
                        &snapshot,
                        environment(),
                        WorkspaceUiStatus::Ready,
                        &mut intents,
                    )
                },
            );
            output.textures_delta.clear();
            (output, intents)
        };
        for should_delete in [false, true] {
            state.request_task_deletion(&row);
            render(&mut state, Vec::new());
            let (shown, intents) = render(&mut state, Vec::new());
            assert!(intents.is_empty());
            let pos = visible_label(
                &shown,
                if should_delete {
                    "Удалить"
                } else {
                    "Отмена"
                },
            )
            .unwrap();
            let mut result = Vec::new();
            for pressed in [true, false] {
                result.extend(
                    render(
                        &mut state,
                        vec![
                            egui::Event::PointerMoved(pos),
                            egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ],
                    )
                    .1,
                );
            }
            if should_delete {
                assert_eq!(
                    result,
                    [ProductIntent::DeleteTask {
                        identity: row.selection_identity()
                    }]
                );
                state.task_delete_finished(false);
            } else {
                assert!(result.is_empty());
            }
            assert!(state.task_editor.is_none());
        }
    }

    #[test]
    fn clicking_favorite_button_emits_typed_identity_and_desired_value() {
        fn frame(
            context: &egui::Context,
            task: &GoogleTask,
            events: Vec<egui::Event>,
            intents: &mut Vec<ProductIntent>,
            star_rect: &mut Option<egui::Rect>,
        ) {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(320.0, 100.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let width = ui.available_width();
                    let origin = ui.cursor().min;
                    super::show_workspace_task_row(ui, task, true, environment(), None, intents);
                    *star_rect = Some(egui::Rect::from_min_size(
                        egui::pos2(origin.x + width - 48.0, origin.y),
                        egui::vec2(24.0, 33.0),
                    ));
                },
            );
            output.textures_delta.clear();
        }

        let context = product_test_context();
        let task = task(None, false);
        let mut intents = Vec::new();
        let mut star_rect = None;
        frame(&context, &task, Vec::new(), &mut intents, &mut star_rect);
        let center = star_rect.expect("star button should be drawn").center();
        frame(
            &context,
            &task,
            vec![
                egui::Event::PointerMoved(center),
                egui::Event::PointerButton {
                    pos: center,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut intents,
            &mut star_rect,
        );
        frame(
            &context,
            &task,
            vec![egui::Event::PointerButton {
                pos: center,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut intents,
            &mut star_rect,
        );

        assert_eq!(
            intents,
            vec![ProductIntent::SetTaskFavorite {
                identity: task.selection_identity(),
                favorite: false,
            }]
        );
    }

    fn drag_task_to_drop_zone(
        source_task: &GoogleTask,
        drop_task: Option<&GoogleTask>,
        destination_board: Option<&str>,
    ) -> Vec<ProductIntent> {
        #[derive(Default)]
        struct DragRects {
            source: Option<egui::Rect>,
            target: Option<egui::Rect>,
        }

        fn frame(
            context: &egui::Context,
            source_task: &GoogleTask,
            drop_task: Option<&GoogleTask>,
            destination_board: Option<&str>,
            events: Vec<egui::Event>,
            intents: &mut Vec<ProductIntent>,
            rects: &mut DragRects,
        ) {
            let payload = TaskDragPayload {
                visual_index: 1,
                identity: source_task.selection_identity(),
                parent: source_task.parent.clone(),
                completed: source_task.completed,
                due: source_task.due,
            };
            let output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(420.0, 180.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    ui.horizontal(|ui| {
                        let source = ui.dnd_drag_source(
                            ui.make_persistent_id((
                                "synthetic-task-source",
                                source_task.task_list_id.as_str(),
                                source_task.id.as_str(),
                            )),
                            payload.clone(),
                            |ui| ui.add_sized([120.0, 32.0], egui::Label::new("Задача")),
                        );
                        rects.source = Some(source.response.rect);
                        let (drop_zone, dropped) = ui
                            .dnd_drop_zone::<TaskDragPayload, _>(egui::Frame::NONE, |ui| {
                                ui.add_sized([160.0, 40.0], egui::Label::new("Цель"))
                            });
                        rects.target = Some(drop_zone.response.rect);
                        if let Some(payload) = dropped.as_deref() {
                            let intent = if let Some(destination_board) = destination_board {
                                task_move_to_board_intent(payload, destination_board)
                            } else {
                                drop_task.and_then(|target| {
                                    task_drop_intent(
                                        payload,
                                        target,
                                        0,
                                        TaskSortMode::Manual,
                                        false,
                                    )
                                })
                            };
                            if let Some(intent) = intent {
                                intents.push(intent);
                            }
                        }
                    });
                },
            );
            output.drop_without_applying_deltas();
        }

        let context = product_test_context();
        let mut intents = Vec::new();
        let mut rects = DragRects::default();
        frame(
            &context,
            source_task,
            drop_task,
            destination_board,
            Vec::new(),
            &mut intents,
            &mut rects,
        );
        let source = rects.source.unwrap().center();
        let target = rects.target.unwrap().center();
        frame(
            &context,
            source_task,
            drop_task,
            destination_board,
            vec![
                egui::Event::PointerMoved(source),
                egui::Event::PointerButton {
                    pos: source,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut intents,
            &mut rects,
        );
        frame(
            &context,
            source_task,
            drop_task,
            destination_board,
            vec![egui::Event::PointerMoved(target)],
            &mut intents,
            &mut rects,
        );
        frame(
            &context,
            source_task,
            drop_task,
            destination_board,
            vec![
                egui::Event::PointerMoved(target),
                egui::Event::PointerButton {
                    pos: target,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut intents,
            &mut rects,
        );
        intents
    }

    #[test]
    fn date_sort_drag_accepts_equal_due_pairs_without_changing_sort_preference() {
        let mut source = task(Some("2026-10-12"), false);
        source.id = "source".to_owned();
        let mut target = task(Some("2026-10-12"), false);
        target.id = "target".to_owned();
        let mut state = ProductUiState::default();
        state.set_task_sort(TaskSortMode::Date);
        let payload = |task: &GoogleTask| TaskDragPayload {
            visual_index: 1,
            identity: task.selection_identity(),
            parent: task.parent.clone(),
            completed: task.completed,
            due: task.due,
        };
        assert_eq!(
            task_drop_intent(&payload(&source), &target, 0, state.task_sort(), false),
            Some(ProductIntent::ReorderTaskBefore {
                identity: source.selection_identity(),
                before: target.selection_identity(),
            })
        );
        target.due = Some(DateOnly::parse("2026-10-13").unwrap());
        assert!(
            task_drop_intent(&payload(&source), &target, 0, TaskSortMode::Date, false).is_none()
        );
        target.due = None;
        assert!(
            task_drop_intent(&payload(&source), &target, 0, TaskSortMode::Date, false).is_none()
        );
        source.due = None;
        assert!(
            task_drop_intent(&payload(&source), &target, 0, TaskSortMode::Date, false).is_some()
        );
        target.completed = true;
        assert!(
            task_drop_intent(&payload(&source), &target, 0, TaskSortMode::Date, false).is_none()
        );
        target.completed = false;
        target.parent = Some("parent".to_owned());
        assert!(
            task_drop_intent(&payload(&source), &target, 0, TaskSortMode::Date, false).is_none()
        );
        target.parent = None;
        assert!(
            task_drop_intent(&payload(&source), &target, 0, TaskSortMode::Title, false).is_none()
        );
        assert_eq!(state.task_sort(), TaskSortMode::Date);
    }

    #[test]
    fn egui_drag_drop_before_emits_typed_reorder_intent() {
        let mut source = task(None, false);
        source.id = "source".to_owned();
        let mut target = task(None, false);
        target.id = "target".to_owned();

        assert_eq!(
            drag_task_to_drop_zone(&source, Some(&target), None),
            vec![ProductIntent::ReorderTaskBefore {
                identity: source.selection_identity(),
                before: target.selection_identity(),
            }]
        );
    }

    #[test]
    fn egui_drag_drop_on_destination_board_emits_typed_move_intent() {
        let mut source = task(None, false);
        source.id = "source".to_owned();
        assert_eq!(
            drag_task_to_drop_zone(&source, None, Some("destination-list")),
            vec![ProductIntent::MoveTaskToBoard {
                identity: source.selection_identity(),
                destination_task_list_id: "destination-list".to_owned(),
            }]
        );
    }

    #[test]
    fn task_form_validates_title_and_keeps_due_as_date_only() {
        let value = task_form_data("  Подготовить встречу  ", "  заметка  ", "2026-02-28").unwrap();
        assert_eq!(value.title, "Подготовить встречу");
        assert_eq!(value.notes.as_deref(), Some("  заметка  "));
        assert_eq!(value.due.unwrap().to_string(), "2026-02-28");

        let value = task_form_data("Задача", " \n ", "").unwrap();
        assert_eq!(value.notes, None);
        assert_eq!(value.due, None);
    }

    #[test]
    fn task_form_rejects_empty_title_and_noncanonical_date() {
        assert_eq!(
            task_form_data("   ", "", ""),
            Err("Введите название задачи.")
        );
        assert_eq!(
            task_form_data("Задача", "", "2026-02-30"),
            Err("Укажите срок в формате YYYY-MM-DD.")
        );
    }

    #[test]
    fn task_reminder_form_preserves_exact_seconds_in_device_timezone() {
        let reminder = task_form_data_with_reminder(
            "Задача",
            "",
            "",
            true,
            "2026-03-19 16:00:45",
            "Europe/Moscow".parse().unwrap(),
        )
        .unwrap()
        .local_reminder_at
        .unwrap();
        assert_eq!(reminder.to_rfc3339(), "2026-03-19T13:00:45+00:00");
        assert_eq!(
            task_form_data_with_reminder(
                "Задача",
                "",
                "",
                true,
                "2026-03-29 02:30:00",
                "Europe/Berlin".parse().unwrap(),
            ),
            Err("Это местное время не существует из-за перехода часов.")
        );
        assert_eq!(
            task_form_data_with_reminder(
                "Задача",
                "",
                "",
                true,
                "2026-10-25 02:30:00",
                "Europe/Berlin".parse().unwrap(),
            ),
            Err("Это местное время неоднозначно из-за перехода часов.")
        );
    }

    #[test]
    fn task_editor_restores_saved_reminder_in_the_device_timezone() {
        let task = task(None, false);
        let reminder = DateTime::parse_from_rfc3339("2026-03-19T13:00:45Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut state = ProductUiState::default();
        state.edit_task_with_reminder(&task, Some(reminder), "Europe/Moscow".parse().unwrap());
        let editor = state.task_editor.as_ref().unwrap();
        assert_eq!(editor.identity, Some(task.selection_identity()));
        assert!(editor.local_reminder_enabled);
        assert_eq!(editor.local_reminder_at, "2026-03-19 16:00:45");
    }

    #[test]
    fn task_list_form_trims_title_and_rejects_empty_values() {
        assert_eq!(task_list_form_data("  Дом  ").unwrap().title, "Дом");
        assert_eq!(task_list_form_data(" \n "), Err("Введите название списка."));
    }

    #[test]
    fn event_start_date_adjusts_only_invalid_ends_and_preserves_duration() {
        use super::{EventEditorDraft, adjust_end_after_selecting_start};

        let zone = chrono_tz::Europe::Moscow;
        let mut editor = EventEditorDraft {
            start: "2026-03-19 13:30".to_owned(),
            end: "2026-03-17 14:15".to_owned(),
            ..EventEditorDraft::default()
        };
        adjust_end_after_selecting_start(&mut editor, "2026-03-17 13:30", zone);
        assert_eq!(editor.end, "2026-03-19 14:15");
        editor.end = "2026-03-20 14:00".to_owned();
        adjust_end_after_selecting_start(&mut editor, "2026-03-17 13:30", zone);
        assert_eq!(editor.end, "2026-03-20 14:00");

        editor.all_day = true;
        editor.start = "2026-03-23".to_owned();
        editor.end = "2026-03-19".to_owned();
        adjust_end_after_selecting_start(&mut editor, "2026-03-17", zone);
        assert_eq!(editor.end, "2026-03-25");
        let zone = chrono_tz::America::Los_Angeles;
        editor.all_day = false;
        editor.start = "2026-03-08 02:30".to_owned();
        editor.end = "2026-03-07 03:00".to_owned();
        adjust_end_after_selecting_start(&mut editor, "2026-03-07 02:30", zone);
        assert_eq!(editor.end, "2026-03-07 03:00");
        assert!(event_form_data("Event", &editor.start, &editor.end, false, zone.name()).is_err());
    }

    #[test]
    fn task_list_editor_stays_open_until_verified_save_and_selects_created_list() {
        let mut state = ProductUiState::default();
        state.create_task_list();
        state.task_list_save_finished(false, None);
        assert!(state.task_list_editor.is_some());

        state.task_list_save_finished(true, Some("created-list".to_owned()));
        assert!(state.task_list_editor.is_none());
        assert_eq!(state.selected_task_list_id.as_deref(), Some("created-list"));
    }

    #[test]
    fn task_list_rename_keeps_selected_composite_identifier() {
        let mut state = ProductUiState::default();
        let task_list = TaskList {
            id: "list-1".to_owned(),
            title: "Home".to_owned(),
            updated: None,
        };
        state.edit_task_list(&task_list);
        state.selected_task_list_id = Some(task_list.id.clone());
        state.task_list_save_finished(true, Some(task_list.id.clone()));
        assert_eq!(state.selected_task_list_id.as_deref(), Some("list-1"));
    }

    #[test]
    fn all_day_event_form_converts_inclusive_last_day_to_exclusive_end() {
        let event = event_form_data(
            "  Поездка  ",
            "2026-03-19",
            "2026-03-21",
            true,
            "Europe/Moscow",
        )
        .unwrap();
        assert_eq!(event.summary, "Поездка");
        assert_eq!(
            event.start,
            EventTimeDraft::AllDay("2026-03-19".parse().unwrap())
        );
        assert_eq!(
            event.end,
            EventTimeDraft::AllDay("2026-03-22".parse().unwrap())
        );
    }

    #[test]
    fn event_time_fields_adapt_when_switching_all_day_mode() {
        assert_eq!(
            event_time_fields_for_mode("2026-03-19 09:00", "2026-03-19 10:00", true),
            ("2026-03-19".to_owned(), "2026-03-19".to_owned())
        );
        assert_eq!(
            event_time_fields_for_mode("2026-03-19", "2026-03-21", false),
            ("2026-03-19 09:00".to_owned(), "2026-03-21 10:00".to_owned())
        );
    }

    #[test]
    fn event_edit_form_preserves_composite_identity_and_inclusive_all_day_end() {
        let event = CalendarEvent::from_api_json(
            r#"{"id":"event-1","summary":"Trip","start":{"date":"2026-03-19"},"end":{"date":"2026-03-22"}}"#,
            "calendar-1",
        )
        .unwrap();
        let calendar = CalendarInfo {
            id: "calendar-1".to_owned(),
            title: "Trips".to_owned(),
            access_role: "writer".to_owned(),
            time_zone_id: Some("Europe/Moscow".to_owned()),
            color_hex: None,
            default_reminders: Some(Vec::new()),
        };
        let mut state = ProductUiState::default();
        assert!(state.edit_event(&event, &calendar, chrono_tz::UTC));
        let editor = state.event_editor.as_ref().unwrap();
        assert_eq!(editor.identity, Some(event.identity()));
        assert!(editor.all_day);
        assert_eq!(editor.start, "2026-03-19");
        assert_eq!(editor.end, "2026-03-21");

        let mut read_only = calendar;
        read_only.access_role = "reader".to_owned();
        assert!(!state.edit_event(&event, &read_only, chrono_tz::UTC));
    }

    #[test]
    fn event_reminder_form_preserves_exact_seconds_in_device_timezone() {
        let now = DateTime::parse_from_rfc3339("2026-03-19T13:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let fire_date = event_reminder_fire_date(
            true,
            "2026-03-19 16:00:45",
            "Europe/Moscow".parse().unwrap(),
            now,
        )
        .unwrap()
        .unwrap();
        assert_eq!(fire_date.to_rfc3339(), "2026-03-19T13:00:45+00:00");
        assert_eq!(
            event_reminder_fire_date(false, "not a date", chrono_tz::UTC, now,),
            Ok(None)
        );
        assert_eq!(
            event_reminder_fire_date(true, "2026-03-19 12:59:59", chrono_tz::UTC, now,),
            Err("Укажите будущее время для локального напоминания.")
        );
    }

    #[test]
    fn event_form_emits_local_reminder_without_adding_it_to_google_event_draft() {
        let event = event_form_data(
            "Review",
            "2026-03-19 16:00",
            "2026-03-19 17:00",
            false,
            "Europe/Moscow",
        )
        .unwrap();
        let fire_date = event_reminder_fire_date(
            true,
            "2026-03-19 15:59:45",
            "Europe/Moscow".parse().unwrap(),
            DateTime::parse_from_rfc3339("2026-03-19T12:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        )
        .unwrap();
        let identity = CalendarEventIdentity {
            calendar_id: "calendar-1".to_owned(),
            event_id: "event-1".to_owned(),
        };
        let intent = event_save_intent(
            Some(identity.clone()),
            identity.calendar_id.clone(),
            event.clone(),
            fire_date,
        );
        assert_eq!(
            intent,
            ProductIntent::SaveEvent {
                identity: Some(identity),
                calendar_id: "calendar-1".to_owned(),
                event: event.clone(),
                local_reminder_at: fire_date,
            }
        );
        assert_eq!(event.location, None);
    }

    #[test]
    fn event_reminder_editor_restores_saved_time_and_rejects_cancelled_event() {
        let event = CalendarEvent::from_api_json(
            r#"{"id":"event-1","summary":"Review","start":{"dateTime":"2026-03-19T16:00:00+03:00"},"end":{"dateTime":"2026-03-19T17:00:00+03:00"}}"#,
            "calendar-1",
        )
        .unwrap();
        let calendar = CalendarInfo {
            id: "calendar-1".to_owned(),
            title: "Work".to_owned(),
            access_role: "writer".to_owned(),
            time_zone_id: Some("Europe/Moscow".to_owned()),
            color_hex: None,
            default_reminders: Some(Vec::new()),
        };
        let fire_date = DateTime::parse_from_rfc3339("2026-03-19T13:00:45Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut state = ProductUiState::default();
        assert!(state.edit_event_with_reminder(
            &event,
            &calendar,
            "Europe/Moscow".parse().unwrap(),
            Some(fire_date),
        ));
        let editor = state.event_editor.as_ref().unwrap();
        assert_eq!(editor.identity, Some(event.identity()));
        assert!(editor.local_reminder_enabled);
        assert_eq!(editor.local_reminder_at, "2026-03-19 16:00:45");

        let mut cancelled = event;
        cancelled.status = Some("cancelled".to_owned());
        assert!(!state.edit_event_with_reminder(
            &cancelled,
            &calendar,
            chrono_tz::UTC,
            Some(fire_date),
        ));
    }

    #[test]
    fn timed_event_form_uses_calendar_timezone_and_rejects_dst_gaps() {
        let event = event_form_data(
            "Встреча",
            "2026-03-19 13:00",
            "2026-03-19 14:30",
            false,
            "Europe/Moscow",
        )
        .unwrap();
        let EventTimeDraft::Timed {
            instant, time_zone, ..
        } = event.start
        else {
            panic!("expected a timed event");
        };
        assert_eq!(
            instant.format("%Y-%m-%dT%H:%M:%S%:z").to_string(),
            "2026-03-19T13:00:00+03:00"
        );
        assert_eq!(time_zone.as_deref(), Some("Europe/Moscow"));

        assert_eq!(
            event_form_data(
                "DST gap",
                "2026-03-08 02:30",
                "2026-03-08 03:30",
                false,
                "America/Los_Angeles",
            ),
            Err("Это местное время не существует из-за перехода часового пояса.")
        );
    }

    #[test]
    fn event_form_rejects_ambiguous_time_and_nonincreasing_interval() {
        assert_eq!(
            event_form_data(
                "Повтор",
                "2026-11-01 01:30",
                "2026-11-01 02:30",
                false,
                "America/Los_Angeles",
            ),
            Err("Это местное время неоднозначно при переходе на летнее время.")
        );
        assert_eq!(
            event_form_data(
                "Ошибка",
                "2026-03-19 14:00",
                "2026-03-19 13:00",
                false,
                "Europe/Moscow",
            ),
            Err("Окончание должно быть позже начала.")
        );
    }

    #[test]
    fn task_columns_reopen_from_the_saved_profile_without_global_or_search_state() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("gcal-layout-{}-{nonce}", std::process::id()));
        let path = directory.join("task-preferences.json");
        let store = crate::task_preferences_store::FileTaskPreferencesStore::new(&path);
        let mut previous = ProductUiState::default();
        previous.set_task_presentation(TaskWorkspacePresentation::Columns);
        previous.set_task_sort(TaskSortMode::Title);
        previous.set_task_search("session only".to_owned());
        store
            .save(previous.task_preferences())
            .expect("store Columns to standalone test profile");
        drop(previous);

        let mut restored = ProductUiState::default();
        restored.restore_task_preferences(
            crate::task_preferences_store::FileTaskPreferencesStore::new(&path).load(),
        );
        assert_eq!(
            restored.task_presentation(),
            TaskWorkspacePresentation::Columns
        );
        assert_eq!(restored.task_sort(), TaskSortMode::Title);
        assert!(restored.task_search.is_empty());

        let context = product_test_context();
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(870.0, 520.0),
                )),
                ..Default::default()
            },
            |ui| {
                restored.show_tasks(
                    ui,
                    &WorkspaceSnapshot::empty(),
                    environment(),
                    WorkspaceUiStatus::Ready,
                    &mut Vec::new(),
                )
            },
        );
        output.textures_delta.clear();
        assert!(visible_label(&output, "Колонки").is_some());
        restored.set_task_presentation(TaskWorkspacePresentation::List);
        store.save(restored.task_preferences()).unwrap();
        let mut fresh = ProductUiState::default();
        fresh.restore_task_preferences(store.load());
        assert_eq!(fresh.task_presentation(), TaskWorkspacePresentation::List);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn workspace_task_controls_keep_their_selected_state() {
        let mut state = ProductUiState::default();
        state.select_workspace(ProductWorkspace::Tasks);
        state.select_task_list(Some("list-1".to_owned()));
        state.set_task_filter(TaskWorkspaceFilter::Overdue);
        state.set_task_presentation(TaskWorkspacePresentation::Columns);
        state.set_task_sort(TaskSortMode::Title);
        state.set_task_search("планирование".to_owned());

        assert_eq!(state.workspace(), ProductWorkspace::Tasks);
        assert_eq!(state.selected_task_list_id(), Some("list-1"));
        assert_eq!(state.task_filter(), TaskWorkspaceFilter::Overdue);
        assert_eq!(
            state.task_presentation(),
            TaskWorkspacePresentation::Columns
        );
        assert_eq!(state.task_sort(), TaskSortMode::Title);
        assert_eq!(state.task_search, "планирование");
    }

    #[test]
    fn completed_task_delete_requires_confirmation_and_ignores_search_filter() {
        fn frame(
            context: &egui::Context,
            state: &mut ProductUiState,
            snapshot: &WorkspaceSnapshot,
            events: Vec<egui::Event>,
            intents: &mut Vec<ProductIntent>,
        ) {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 650.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    state.show_tasks(
                        ui,
                        snapshot,
                        environment(),
                        WorkspaceUiStatus::Ready,
                        intents,
                    );
                    state.show_completed_task_delete_confirmation(ui.ctx(), snapshot, intents);
                },
            );
            output.textures_delta.clear();
        }

        fn click(
            context: &egui::Context,
            state: &mut ProductUiState,
            snapshot: &WorkspaceSnapshot,
            position: egui::Pos2,
            intents: &mut Vec<ProductIntent>,
        ) {
            frame(
                context,
                state,
                snapshot,
                vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                intents,
            );
            frame(
                context,
                state,
                snapshot,
                vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                intents,
            );
        }

        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.select_task_list(Some("list-1".to_owned()));
        state.set_task_search("does not match".to_owned());
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.task_lists = vec![
            TaskList {
                id: "list-1".to_owned(),
                title: "Home".to_owned(),
                updated: None,
            },
            TaskList {
                id: "list-2".to_owned(),
                title: "Work".to_owned(),
                updated: None,
            },
        ];
        let mut completed = task(None, true);
        completed.title = "completed".to_owned();
        let mut other_board = task(None, true);
        other_board.id = "other-board".to_owned();
        other_board.task_list_id = "list-2".to_owned();
        let mut active = task(None, false);
        active.id = "active".to_owned();
        let mut deleted = task(None, true);
        deleted.id = "deleted".to_owned();
        deleted.deleted = true;
        snapshot.tasks = vec![completed.clone(), other_board, active, deleted];

        let mut intents = Vec::new();
        frame(&context, &mut state, &snapshot, Vec::new(), &mut intents);
        let menu = state.task_options_menu_rect.center();
        click(&context, &mut state, &snapshot, menu, &mut intents);
        frame(&context, &mut state, &snapshot, Vec::new(), &mut intents);
        let request = state.completed_delete_request_rect.center();
        click(&context, &mut state, &snapshot, request, &mut intents);
        assert!(
            intents.is_empty(),
            "requesting deletion must only open confirmation"
        );
        assert_eq!(
            state.completed_delete_confirmation,
            Some(vec![completed.selection_identity()])
        );

        // `Window` settles its first-pass position and hit-test rectangles on
        // the next frame before the confirmation button can receive a click.
        frame(&context, &mut state, &snapshot, Vec::new(), &mut intents);
        let confirm = state.completed_delete_confirm_rect.center();
        click(&context, &mut state, &snapshot, confirm, &mut intents);
        assert_eq!(
            intents,
            vec![ProductIntent::DeleteCompletedTasks {
                identities: vec![completed.selection_identity()],
            }]
        );
        assert!(state.completed_delete_in_progress);
    }

    #[test]
    fn event_creation_reports_a_blocked_verification_instead_of_an_offline_error() {
        use WorkspaceUiStatus::{Demo, Offline, Ready, VerificationRequired};
        assert_eq!(super::event_create_unavailable(Ready, true, true), None);
        assert!(
            super::event_create_unavailable(Ready, true, false)
                .unwrap()
                .contains("календаря")
        );
        assert!(
            super::event_create_unavailable(VerificationRequired, true, true)
                .unwrap()
                .contains("предыдущее изменение")
        );
        assert!(super::event_create_unavailable(Offline, true, true).is_some());
        assert!(super::event_create_unavailable(Demo, false, true).is_some());
        assert_eq!(
            status_label(VerificationRequired),
            "Нужна проверка изменения"
        );
    }

    #[test]
    fn sync_and_calendar_content_states_have_user_facing_labels() {
        assert_eq!(status_label(WorkspaceUiStatus::Loading), "Синхронизация…");
        assert_eq!(status_label(WorkspaceUiStatus::Offline), "Офлайн");
        assert_eq!(
            status_label(WorkspaceUiStatus::Demo),
            "Демо-данные · только просмотр"
        );
        assert_eq!(
            calendar_content_label(crate::calendar_projection::CalendarContentState::UnknownRange),
            "Данные за этот период ещё не загружены."
        );
        assert_eq!(
            calendar_content_label(crate::calendar_projection::CalendarContentState::EmptyRange),
            "На этот период событий и задач нет."
        );
        assert_eq!(
            calendar_content_label(crate::calendar_projection::CalendarContentState::NoResults),
            "Поиск не нашёл совпадений."
        );
    }

    #[test]
    fn range_caption_uses_local_period_boundaries() {
        let environment = environment();
        let range = crate::calendar_ranges::CalendarDatePolicy::range_containing(
            environment.now,
            CalendarPresentationMode::Week,
            environment.time_zone,
            environment.first_weekday,
        )
        .unwrap();
        assert_eq!(
            range_caption(&range, CalendarPresentationMode::Week),
            "7 декабря – 13 декабря 2026"
        );
    }

    #[test]
    fn month_weekday_headers_follow_the_saved_week_start() {
        assert_eq!(
            weekday_headers(1),
            ["ВС", "ПН", "ВТ", "СР", "ЧТ", "ПТ", "СБ"]
        );
        assert_eq!(
            weekday_headers(2),
            ["ПН", "ВТ", "СР", "ЧТ", "ПТ", "СБ", "ВС"]
        );
        assert_eq!(
            weekday_headers(0),
            ["ПН", "ВТ", "СР", "ЧТ", "ПТ", "СБ", "ВС"]
        );
    }

    #[test]
    fn sign_out_is_exclusive_to_the_working_rest_profile() {
        let mut state = ProductUiState::default();
        assert!(!state.can_show_google_sign_out(environment()));
        state.set_google_sign_out_available(true);
        assert!(state.can_show_google_sign_out(environment()));
        state.set_demo_mode(true);
        assert!(!state.can_show_google_sign_out(environment()));
        state.set_demo_mode(false);
        state.set_account_preview(true);
        assert!(!state.can_show_google_sign_out(environment()));
        state.set_account_preview(false);
        state.google_transport = ProductTransport::Gws;
        assert!(!state.can_show_google_sign_out(environment()));
        state.google_transport = ProductTransport::GoogleRest;
        assert!(!state.can_show_google_sign_out(ProductUiEnvironment {
            external_services_enabled: false,
            ..environment()
        }));
    }

    #[test]
    fn settings_checkbox_emits_a_typed_intent_without_optimistic_state_change() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.set_settings_open(true);
        let mut intents = Vec::new();
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(700.0, 500.0));
        let render = |state: &mut ProductUiState, intents: &mut Vec<_>, events| {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(viewport),
                    events,
                    ..Default::default()
                },
                |ui| state.show_settings_sheet(ui.ctx(), environment(), intents),
            );
            output.textures_delta.clear();
            output
        };
        render(&mut state, &mut intents, Vec::new());
        let mut frame = render(&mut state, &mut intents, Vec::new());
        const LABEL: &str = "Автоматические уведомления о событиях";
        for _ in 0..15 {
            if visible_label(&frame, LABEL).is_some() {
                break;
            }
            frame = render(
                &mut state,
                &mut intents,
                vec![
                    egui::Event::PointerMoved(viewport.center()),
                    chrome_wheel(egui::vec2(0.0, -85.0)),
                ],
            );
        }
        let position = visible_label(&frame, LABEL).expect("notification choice in scrolled sheet");
        for pressed in [true, false] {
            render(
                &mut state,
                &mut intents,
                vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert_eq!(
            intents,
            vec![ProductIntent::SetAutomaticNotificationsEnabled(false)]
        );
        assert!(state.automatic_notifications_enabled);
    }

    #[test]
    fn diagnostics_controls_emit_typed_intents_and_reflect_app_restores() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        let mut intents = Vec::new();

        assert!(!state.diagnostics_enabled());
        assert_eq!(
            state.diagnostics_status(),
            "Локальная диагностика выключена."
        );

        click_settings_control(&context, &mut state, &mut intents, |controls| {
            controls.diagnostics_enabled
        });
        assert_eq!(intents, vec![ProductIntent::SetDiagnosticsEnabled(true)]);
        assert!(
            !state.diagnostics_enabled(),
            "the UI waits for app persistence"
        );

        state.restore_diagnostics_settings(true, "Диагностика включена.");
        assert!(state.diagnostics_enabled());
        assert_eq!(state.diagnostics_status(), "Диагностика включена.");
        intents.clear();

        click_settings_control(&context, &mut state, &mut intents, |controls| {
            controls.diagnostics_open_folder
        });
        assert_eq!(intents, vec![ProductIntent::OpenDiagnosticsFolder]);
        state.set_diagnostics_status("Папка логов открыта.");
        assert_eq!(state.diagnostics_status(), "Папка логов открыта.");
        intents.clear();

        click_settings_control(&context, &mut state, &mut intents, |controls| {
            controls.diagnostics_clear
        });
        assert_eq!(intents, vec![ProductIntent::ClearDiagnostics]);
        assert_eq!(
            state.diagnostics_status(),
            "Папка логов открыта.",
            "the UI waits for app-side clear completion"
        );
        state.set_diagnostics_status("Логи удалены.");
        assert_eq!(state.diagnostics_status(), "Логи удалены.");

        intents.clear();
        click_settings_control(&context, &mut state, &mut intents, |controls| {
            controls.diagnostics_enabled
        });
        assert_eq!(intents, vec![ProductIntent::SetDiagnosticsEnabled(false)]);
        assert!(state.diagnostics_enabled());
        state.restore_diagnostics_settings(false, "Локальная диагностика выключена.");
        assert!(!state.diagnostics_enabled());
        assert_eq!(
            state.diagnostics_status(),
            "Локальная диагностика выключена."
        );
    }

    #[test]
    fn google_onboarding_routes_sign_in_only_when_external_services_are_enabled() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        let mut synthetic = environment();
        synthetic.external_services_enabled = false;
        assert!(
            click_onboarding_control(
                &context,
                &mut state,
                synthetic,
                WorkspaceUiStatus::SetupRequired,
                |state| state.onboarding_control_rects.sign_in,
            )
            .is_empty()
        );

        let normal = environment();
        assert_eq!(
            click_onboarding_control(
                &context,
                &mut state,
                normal,
                WorkspaceUiStatus::SetupRequired,
                |state| state.onboarding_control_rects.sign_in,
            ),
            vec![ProductIntent::SignIn]
        );
        assert_eq!(
            click_onboarding_control(
                &context,
                &mut state,
                normal,
                WorkspaceUiStatus::SigningIn,
                |state| state.onboarding_control_rects.cancel_sign_in,
            ),
            vec![ProductIntent::CancelSignIn]
        );
        assert_eq!(
            click_onboarding_control(
                &context,
                &mut state,
                normal,
                WorkspaceUiStatus::SetupRequired,
                |state| state.onboarding_control_rects.open_settings,
            ),
            vec![ProductIntent::OpenSettings]
        );
    }

    #[test]
    fn synthetic_startup_preferences_suppress_updater_and_login_item_actions() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.set_startup_preferences_open(true);
        state.restore_updater_settings(true, true, true, "Версия 0.2.1", "Обновления доступны.");
        state.restore_login_item_settings(false, true, "Запуск при входе выключен.");
        state.set_login_item_state(false, true, "Требуется подтверждение macOS.");
        let mut synthetic = environment();
        synthetic.external_services_enabled = false;

        let mut intents = Vec::new();
        let controls: [fn(super::OnboardingControlRects) -> egui::Rect; 2] = [
            |controls: super::OnboardingControlRects| controls.startup_updates,
            |controls: super::OnboardingControlRects| controls.startup_login_item,
        ];
        for rect in controls {
            run_onboarding_frame(
                &context,
                &mut state,
                synthetic,
                WorkspaceUiStatus::Ready,
                Vec::new(),
            );
            let position = rect(state.onboarding_control_rects).center();
            for pressed in [true, false] {
                intents.extend(run_onboarding_frame(
                    &context,
                    &mut state,
                    synthetic,
                    WorkspaceUiStatus::Ready,
                    vec![
                        egui::Event::PointerMoved(position),
                        egui::Event::PointerButton {
                            pos: position,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                ));
            }
        }
        assert!(intents.is_empty());

        let complete = click_onboarding_control(
            &context,
            &mut state,
            synthetic,
            WorkspaceUiStatus::Ready,
            |state| state.onboarding_control_rects.startup_complete,
        );
        assert_eq!(complete, vec![ProductIntent::CompleteStartupPreferences]);
        assert!(
            state.startup_preferences_open(),
            "the app confirms completion"
        );
    }

    #[test]
    fn synthetic_settings_suppress_transport_gws_and_updater_actions() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.set_settings_open(true);
        state.restore_google_transport_settings(
            ProductTransport::GoogleRest,
            "/opt/homebrew/bin/gws",
            "Используется подключение аккаунта Google.",
        );
        state.restore_updater_settings(true, true, true, "Версия 0.2.1", "Обновления доступны.");
        state.restore_login_item_settings(false, true, "Запуск при входе выключен.");
        state.set_login_item_state(false, true, "Требуется подтверждение macOS.");
        let mut synthetic = environment();
        synthetic.external_services_enabled = false;
        let mut intents = Vec::new();

        click_settings_control_with_environment(
            &context,
            &mut state,
            synthetic,
            &mut intents,
            |controls| controls.automatic_notifications,
        );
        click_settings_control_with_environment(
            &context,
            &mut state,
            synthetic,
            &mut intents,
            |controls| controls.gws_transport,
        );
        assert!(intents.is_empty());

        state.restore_google_transport_settings(
            ProductTransport::Gws,
            "/opt/homebrew/bin/gws",
            "gws доступен.",
        );
        click_settings_control_with_environment(
            &context,
            &mut state,
            synthetic,
            &mut intents,
            |controls| controls.gws_path_check,
        );
        click_settings_control_with_environment(
            &context,
            &mut state,
            synthetic,
            &mut intents,
            |controls| controls.automatic_updates,
        );
        click_settings_control_with_environment(
            &context,
            &mut state,
            synthetic,
            &mut intents,
            |controls| controls.check_updates,
        );
        click_settings_control_with_environment(
            &context,
            &mut state,
            synthetic,
            &mut intents,
            |controls| controls.login_at_startup,
        );
        click_settings_control_with_environment(
            &context,
            &mut state,
            synthetic,
            &mut intents,
            |controls| controls.open_login_item_settings,
        );
        assert!(intents.is_empty());
    }

    #[test]
    fn normal_settings_emit_transport_path_and_updater_intents() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.set_settings_open(true);
        state.restore_google_transport_settings(
            ProductTransport::Gws,
            " /opt/homebrew/bin/gws ",
            "gws доступен.",
        );
        state.gws_executable_path_draft = " /opt/homebrew/bin/gws ".to_owned();
        state.restore_updater_settings(true, true, true, "Версия 0.2.1", "Обновления доступны.");
        let mut intents = Vec::new();
        let normal = environment();

        state.restore_google_transport_settings(
            ProductTransport::GoogleRest,
            "/opt/homebrew/bin/gws",
            "Используется подключение аккаунта Google.",
        );
        click_settings_control_with_environment(
            &context,
            &mut state,
            normal,
            &mut intents,
            |controls| controls.gws_transport,
        );
        assert_eq!(
            intents,
            vec![ProductIntent::SetGoogleTransport(ProductTransport::Gws)]
        );
        intents.clear();

        state.restore_google_transport_settings(
            ProductTransport::Gws,
            " /opt/homebrew/bin/gws ",
            "gws доступен.",
        );
        click_settings_control_with_environment(
            &context,
            &mut state,
            normal,
            &mut intents,
            |controls| controls.gws_path_check,
        );
        assert_eq!(
            intents,
            vec![
                ProductIntent::SetGwsExecutablePath("/opt/homebrew/bin/gws".to_owned()),
                ProductIntent::CheckGwsExecutable,
            ]
        );
        intents.clear();
        click_settings_control_with_environment(
            &context,
            &mut state,
            normal,
            &mut intents,
            |controls| controls.automatic_updates,
        );
        assert_eq!(
            intents,
            vec![ProductIntent::SetAutomaticUpdatesEnabled(false)]
        );
        intents.clear();
        click_settings_control_with_environment(
            &context,
            &mut state,
            normal,
            &mut intents,
            |controls| controls.check_updates,
        );
        assert_eq!(intents, vec![ProductIntent::CheckForUpdates]);
        intents.clear();
        state.restore_login_item_settings(false, true, "Запуск при входе выключен.");
        state.set_login_item_state(false, true, "Требуется подтверждение macOS.");
        click_settings_control_with_environment(
            &context,
            &mut state,
            normal,
            &mut intents,
            |controls| controls.login_at_startup,
        );
        assert_eq!(intents, vec![ProductIntent::SetLoginAtStartup(true)]);
        intents.clear();
        click_settings_control_with_environment(
            &context,
            &mut state,
            normal,
            &mut intents,
            |controls| controls.open_login_item_settings,
        );
        assert_eq!(intents, vec![ProductIntent::OpenLoginItemSettings]);
        assert_eq!(state.gws_executable_path(), " /opt/homebrew/bin/gws ");
    }

    #[test]
    fn support_sheet_emits_fixed_provider_actions() {
        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.set_settings_open(true);
        let mut intents = Vec::new();

        click_settings_control(&context, &mut state, &mut intents, |controls| {
            controls.open_support
        });
        assert_eq!(intents, vec![ProductIntent::OpenSupport]);
        assert!(state.support_open);
        intents.clear();
        click_support_control(&context, &mut state, &mut intents, "Boosty");
        assert_eq!(state.support_provider, SupportProvider::Boosty);

        click_support_control(&context, &mut state, &mut intents, "Открыть Boosty");
        assert_eq!(
            intents,
            vec![ProductIntent::OpenSupportPage(SupportProvider::Boosty)]
        );
        intents.clear();
        click_support_control(&context, &mut state, &mut intents, "Скопировать ссылку");
        assert_eq!(
            intents,
            vec![ProductIntent::CopySupportLink(SupportProvider::Boosty)]
        );
        assert_eq!(
            SupportProvider::Boosty.url(),
            "https://boosty.to/gcalendar/donate"
        );
    }

    #[test]
    fn settings_choice_controls_emit_appearance_and_week_start_intents() {
        fn click_rect(
            context: &egui::Context,
            rect: egui::Rect,
            screen_rect: egui::Rect,
            state: &mut ProductUiState,
            intents: &mut Vec<ProductIntent>,
        ) {
            let position = rect.center();
            for pressed in [true, false] {
                let mut output = context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen_rect),
                        events: vec![
                            egui::Event::PointerMoved(position),
                            egui::Event::PointerButton {
                                pos: position,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ],
                        ..Default::default()
                    },
                    |ui| {
                        let _ = state.show_settings_contents(ui, environment(), intents, true);
                    },
                );
                output.textures_delta.clear();
            }
        }

        let context = product_test_context();
        let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(700.0, 700.0));
        let mut state = ProductUiState::default();
        let mut intents = Vec::new();
        let controls = std::cell::Cell::new(super::SettingsControlRects::default());
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(screen_rect),
                ..Default::default()
            },
            |ui| controls.set(state.show_settings_contents(ui, environment(), &mut intents, true)),
        );
        output.textures_delta.clear();

        let controls = controls.get();
        click_rect(
            &context,
            controls.dark_appearance,
            screen_rect,
            &mut state,
            &mut intents,
        );
        click_rect(
            &context,
            controls.sunday_week_start,
            screen_rect,
            &mut state,
            &mut intents,
        );

        assert!(intents.contains(&ProductIntent::SetAppearance(AppearancePreference::Dark)));
        assert!(intents.contains(&ProductIntent::SetCalendarWeekStart(
            CalendarWeekStart::Sunday
        )));
    }

    #[test]
    fn theme_switch_updates_every_semantic_color_role() {
        use super::UiPalette;

        let light = UiPalette::for_theme(egui::Theme::Light);
        let dark = UiPalette::for_theme(egui::Theme::Dark);
        assert_ne!(light.canvas, dark.canvas);
        assert_ne!(light.surface, dark.surface);
        assert_ne!(light.text_primary, dark.text_primary);
        assert_ne!(light.text_secondary, dark.text_secondary);
        assert_ne!(light.accent, dark.accent);
        assert_ne!(light.task, dark.task);
        assert_ne!(light.divider, dark.divider);

        let mut state = ProductUiState::default();
        state.set_theme(egui::Theme::Dark);
        assert_eq!(state.palette(), dark);
        state.set_theme(egui::Theme::Light);
        assert_eq!(state.palette(), light);
    }

    #[test]
    fn system_theme_tracks_egui_updates_after_startup() {
        use super::UiPalette;

        let context = product_test_context();
        context.set_theme(egui::ThemePreference::System);
        let mut state = ProductUiState::default();

        for system_theme in [egui::Theme::Light, egui::Theme::Dark, egui::Theme::Light] {
            let mut output = context.run_ui(
                egui::RawInput {
                    system_theme: Some(system_theme),
                    ..Default::default()
                },
                |_| {},
            );
            output.textures_delta.clear();
            state.set_theme(context.theme());
            assert_eq!(context.theme(), system_theme);
            assert_eq!(state.palette(), UiPalette::for_theme(system_theme));
        }
    }

    #[test]
    fn shortcut_settings_ui_validates_saves_and_resets_through_typed_intents() {
        fn frame(
            context: &egui::Context,
            state: &mut ProductUiState,
            events: Vec<egui::Event>,
            intents: &mut Vec<ProductIntent>,
        ) {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000.0, 1900.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let _ = state.show_settings_contents(ui, environment(), intents, true);
                },
            );
            output.textures_delta.clear();
        }

        fn click_shortcut_control(
            context: &egui::Context,
            state: &mut ProductUiState,
            action: Option<ShortcutAction>,
            intents: &mut Vec<ProductIntent>,
        ) {
            // Let egui register the previous pass's widget rectangles before
            // sending the pointer press/release pair.
            frame(context, state, Vec::new(), intents);
            let position = action.map_or(state.shortcut_reset_rect, |action| {
                state.shortcut_apply_rects[&action]
            });
            assert!(
                position.is_positive() && position.bottom() < 1900.0,
                "shortcut control should be visible in the unscrolled test harness",
            );
            for pressed in [true, false] {
                frame(
                    context,
                    state,
                    vec![
                        egui::Event::PointerMoved(position.center()),
                        egui::Event::PointerButton {
                            pos: position.center(),
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    intents,
                );
            }
        }

        let context = product_test_context();
        let mut state = ProductUiState::default();
        state.set_settings_open(true);
        let action = ShortcutAction::Search;
        let mut intents = Vec::new();

        state
            .shortcut_drafts
            .insert(action, ShortcutBinding::new("t"));
        click_shortcut_control(&context, &mut state, Some(action), &mut intents);
        assert!(
            intents.is_empty(),
            "a conflicting shortcut must not emit an intent"
        );
        assert_eq!(
            state.shortcut_errors.get(&action).map(String::as_str),
            Some("Сочетание уже используется: Сегодня.")
        );

        let mut valid = ShortcutBinding::new("G");
        valid.command = false;
        valid.option = true;
        state.shortcut_drafts.insert(action, valid.clone());
        click_shortcut_control(&context, &mut state, Some(action), &mut intents);
        assert_eq!(
            intents,
            vec![ProductIntent::SaveWorkspaceShortcutBinding {
                action,
                binding: ShortcutBinding {
                    key: "g".to_owned(),
                    ..valid.clone()
                },
            }]
        );
        assert_eq!(
            state.workspace_shortcut_settings().binding(action),
            ShortcutBinding::new("f"),
            "the UI must wait for the owner to restore persisted settings"
        );

        let mut persisted = WorkspaceShortcutSettings::default();
        assert_eq!(persisted.update(valid, action), None);
        state.restore_workspace_shortcuts(persisted);
        assert_eq!(state.workspace_shortcut_settings().binding(action).key, "g");
        assert!(state.shortcut_errors.is_empty());
        assert_eq!(state.shortcut_drafts[&action].key, "g");

        intents.clear();
        click_shortcut_control(&context, &mut state, None, &mut intents);
        assert_eq!(intents, vec![ProductIntent::ResetWorkspaceShortcuts]);
        assert_eq!(
            state.workspace_shortcut_settings().binding(action).key,
            "g",
            "reset waits for the persisted defaults to be restored"
        );
    }

    #[test]
    fn workspace_shortcut_key_mapping_covers_printable_ascii_and_shifted_symbols() {
        for byte in 33..=126 {
            let key = char::from(byte).to_string();
            assert!(super::workspace_shortcut_key(&key).is_some(), "key {key:?}");
        }

        for (symbol, logical_key) in [
            ("!", egui::Key::Exclamationmark),
            ("@", egui::Key::Num2),
            ("_", egui::Key::Minus),
            ("+", egui::Key::Plus),
            ("{", egui::Key::OpenCurlyBracket),
            ("}", egui::Key::CloseCurlyBracket),
            ("|", egui::Key::Pipe),
            (":", egui::Key::Colon),
            ("\"", egui::Key::Quote),
            ("<", egui::Key::Comma),
            (">", egui::Key::Period),
            ("?", egui::Key::Questionmark),
            ("~", egui::Key::Backtick),
        ] {
            assert_eq!(
                super::workspace_shortcut_key(symbol),
                Some((logical_key, true)),
                "symbol {symbol:?} must include its implicit Shift"
            );
        }
        assert_eq!(
            super::workspace_shortcut_key("["),
            Some((egui::Key::OpenBracket, false))
        );
    }

    #[test]
    fn native_menu_uses_workspace_command_guards_for_signed_out_and_modal_ui() {
        use crate::shortcut_preferences::WorkspaceShortcutAction;

        let mut state = ProductUiState::default();
        let normal = environment();
        let snapshot = WorkspaceSnapshot::empty();
        let ready = WorkspaceUiStatus::Ready;
        let mut intents = Vec::new();

        assert!(state.workspace_action_enabled(WorkspaceShortcutAction::Refresh, normal, ready));
        state.dispatch_workspace_action(
            WorkspaceShortcutAction::Tasks,
            &snapshot,
            normal,
            ready,
            &mut intents,
        );
        assert_eq!(
            intents,
            vec![ProductIntent::SelectWorkspace(ProductWorkspace::Tasks)]
        );
        assert_eq!(state.workspace, ProductWorkspace::Tasks);

        state.calendar_creator.open();
        intents.clear();
        state.dispatch_workspace_action(
            WorkspaceShortcutAction::Calendar,
            &snapshot,
            normal,
            ready,
            &mut intents,
        );
        assert!(intents.is_empty());
        assert_eq!(state.workspace, ProductWorkspace::Tasks);

        let state = ProductUiState::default();
        assert!(!state.workspace_action_enabled(
            WorkspaceShortcutAction::Search,
            normal,
            WorkspaceUiStatus::SetupRequired,
        ));
        let synthetic = ProductUiEnvironment {
            external_services_enabled: false,
            ..normal
        };
        for action in [
            WorkspaceShortcutAction::Refresh,
            WorkspaceShortcutAction::NewItem,
        ] {
            assert!(!state.workspace_action_enabled(action, synthetic, ready));
        }
    }

    #[test]
    fn workspace_shortcuts_route_all_actions_with_exact_modifiers() {
        let command = egui::Modifiers {
            command: true,
            mac_cmd: true,
            ..Default::default()
        };

        for (action, key) in [
            (ShortcutAction::Search, egui::Key::F),
            (ShortcutAction::Today, egui::Key::T),
            (ShortcutAction::NewItem, egui::Key::N),
            (ShortcutAction::Refresh, egui::Key::R),
            (ShortcutAction::Calendar, egui::Key::Num1),
            (ShortcutAction::Tasks, egui::Key::Num2),
            (ShortcutAction::PreviousPeriod, egui::Key::OpenBracket),
            (ShortcutAction::NextPeriod, egui::Key::CloseBracket),
            (ShortcutAction::ToggleSidebar, egui::Key::B),
        ] {
            let context = product_test_context();
            let mut state = ProductUiState::default();
            if action == ShortcutAction::Today {
                state.calendar_cursor = Some(environment().now - chrono::Duration::days(2));
            }
            let intents =
                run_shortcut_frame(&context, &mut state, vec![key_press(key, command, false)]);

            match action {
                ShortcutAction::Search => {
                    assert!(intents.is_empty());
                    assert!(state.search_focus_requested);
                    run_shortcut_frame(&context, &mut state, Vec::new());
                    assert!(context.text_edit_focused());
                }
                ShortcutAction::Today => {
                    assert_eq!(intents, vec![ProductIntent::GoToToday]);
                    assert_eq!(state.calendar_cursor(environment()), environment().now);
                }
                ShortcutAction::NewItem => assert!(state.event_editor.is_some()),
                ShortcutAction::Refresh => assert_eq!(intents, vec![ProductIntent::Refresh]),
                ShortcutAction::Calendar => {
                    assert_eq!(state.workspace(), ProductWorkspace::Calendar);
                    assert_eq!(
                        intents,
                        vec![ProductIntent::SelectWorkspace(ProductWorkspace::Calendar)]
                    );
                }
                ShortcutAction::Tasks => {
                    assert_eq!(state.workspace(), ProductWorkspace::Tasks);
                    assert_eq!(
                        intents,
                        vec![ProductIntent::SelectWorkspace(ProductWorkspace::Tasks)]
                    );
                }
                ShortcutAction::PreviousPeriod => {
                    assert_eq!(
                        intents,
                        vec![ProductIntent::NavigateCalendar { amount: -1 }]
                    );
                    assert_eq!(
                        state.calendar_cursor(environment()),
                        environment().now - chrono::Duration::days(7)
                    );
                }
                ShortcutAction::NextPeriod => {
                    assert_eq!(intents, vec![ProductIntent::NavigateCalendar { amount: 1 }]);
                    assert_eq!(
                        state.calendar_cursor(environment()),
                        environment().now + chrono::Duration::days(7)
                    );
                }
                ShortcutAction::ToggleSidebar => assert!(!state.sidebar_visible),
            }
        }

        let context = product_test_context();
        let mut tasks = ProductUiState::default();
        tasks.select_workspace(ProductWorkspace::Tasks);
        run_shortcut_frame(
            &context,
            &mut tasks,
            vec![key_press(egui::Key::N, command, false)],
        );
        assert!(tasks.task_editor.is_some());

        let context = product_test_context();
        let mut state = ProductUiState {
            search_focus_requested: true,
            ..ProductUiState::default()
        };
        run_shortcut_frame(&context, &mut state, Vec::new());
        let intents = run_shortcut_frame(
            &context,
            &mut state,
            vec![key_press(egui::Key::T, command, false)],
        );
        assert!(intents.is_empty(), "focused TextEdit owns keyboard input");

        for modifiers in [
            egui::Modifiers {
                ctrl: true,
                ..command
            },
            egui::Modifiers {
                alt: true,
                ..command
            },
            egui::Modifiers {
                shift: true,
                ..command
            },
        ] {
            let context = product_test_context();
            let mut state = ProductUiState::default();
            assert!(
                run_shortcut_frame(
                    &context,
                    &mut state,
                    vec![key_press(egui::Key::T, modifiers, false)],
                )
                .is_empty()
            );
            assert!(state.calendar_cursor.is_none());
        }

        let context = product_test_context();
        let mut state = ProductUiState::default();
        let first = run_shortcut_frame(
            &context,
            &mut state,
            vec![key_press(egui::Key::T, command, false)],
        );
        assert_eq!(first, vec![ProductIntent::GoToToday]);
        let cursor_after_first = state.calendar_cursor;
        let repeated = run_shortcut_frame(
            &context,
            &mut state,
            vec![key_press(egui::Key::T, command, false)],
        );
        assert!(
            repeated.is_empty(),
            "repeated key should be ignored: {repeated:?}"
        );
        assert_eq!(state.calendar_cursor, cursor_after_first);
    }

    #[test]
    fn punctuation_shortcuts_match_logical_key_and_required_shift() {
        let action = ShortcutAction::Search;
        let binding = ShortcutBinding::new("@");
        let mut settings = WorkspaceShortcutSettings::default();
        assert_eq!(settings.update(binding, action), None);

        let mut state = ProductUiState::default();
        state.restore_workspace_shortcuts(settings);
        let context = product_test_context();
        let shifted_command = egui::Modifiers {
            command: true,
            mac_cmd: true,
            shift: true,
            ..Default::default()
        };
        assert!(
            run_shortcut_frame(
                &context,
                &mut state,
                vec![key_press(egui::Key::Num2, shifted_command, false)],
            )
            .is_empty()
        );
        assert!(state.search_focus_requested);

        let context = product_test_context();
        let mut state = ProductUiState::default();
        let mut binding = ShortcutBinding::new("g");
        binding.shift = true;
        let mut settings = WorkspaceShortcutSettings::default();
        assert_eq!(settings.update(binding, action), None);
        state.restore_workspace_shortcuts(settings);
        assert!(
            run_shortcut_frame(
                &context,
                &mut state,
                vec![key_press(egui::Key::G, shifted_command, false)],
            )
            .is_empty()
        );
        assert!(state.search_focus_requested);

        let context = product_test_context();
        let mut state = ProductUiState::default();
        let mut binding = ShortcutBinding::new("g");
        binding.command = false;
        binding.option = true;
        binding.control = true;
        binding.shift = true;
        let mut settings = WorkspaceShortcutSettings::default();
        assert_eq!(settings.update(binding, action), None);
        state.restore_workspace_shortcuts(settings);
        let control_option_shift = egui::Modifiers {
            alt: true,
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        assert!(
            run_shortcut_frame(
                &context,
                &mut state,
                vec![key_press(egui::Key::G, control_option_shift, false)],
            )
            .is_empty()
        );
        assert!(state.search_focus_requested);

        let context = product_test_context();
        let mut state = ProductUiState::default();
        let command_without_mac_alias = egui::Modifiers {
            command: true,
            ..Default::default()
        };
        assert!(
            run_shortcut_frame(
                &context,
                &mut state,
                vec![key_press(egui::Key::F, command_without_mac_alias, false,)],
            )
            .is_empty()
        );
        assert!(!state.search_focus_requested);
    }

    #[test]
    fn notification_status_copy_matches_swift_without_exposing_runtime_identifiers() {
        let status = NotificationStatus {
            authorization: NotificationAuthorization::Authorized,
            pending_count: 2,
            delivered_count: 3,
            alert_setting: NotificationSetting::Enabled,
            sound_setting: NotificationSetting::Disabled,
            alert_style: NotificationAlertStyle::Alert,
            foreground_delegate_ready: true,
        };
        let lines = ProductUiState::notification_status_lines(&status);
        assert_eq!(lines[0], "Уведомления разрешены.");
        assert_eq!(lines[1], "Показ уведомлений: включён · звук: выключен.");
        assert_eq!(lines[2], "Стиль: предупреждения — остаются до закрытия.");
        assert_eq!(lines[3], "Ожидают доставки: 2 · в Центре уведомлений: 3.");
        assert_eq!(lines[4], "Показ при открытом приложении настроен.");
        let copy = lines.join(" ");
        for raw_identifier in [
            "authorized",
            "enabled",
            "disabled",
            "alert_style",
            "foreground",
            "delegate",
        ] {
            assert!(!copy.contains(raw_identifier));
        }

        let unavailable = NotificationStatus {
            authorization: NotificationAuthorization::Unknown,
            alert_setting: NotificationSetting::NotSupported,
            sound_setting: NotificationSetting::NotQueried,
            alert_style: NotificationAlertStyle::Unknown,
            foreground_delegate_ready: false,
            ..NotificationStatus::default()
        };
        let lines = ProductUiState::notification_status_lines(&unavailable);
        assert_eq!(
            lines[1],
            "Показ уведомлений: недоступен · звук: ещё не проверен."
        );
        assert_eq!(lines[4], "Показ при открытом приложении недоступен.");
        assert!(!lines.join(" ").contains("not_supported"));

        for (authorization, expected) in [
            (
                NotificationAuthorization::Denied,
                "Уведомления отключены. Разрешите их для g-calendar в настройках macOS.",
            ),
            (
                NotificationAuthorization::NotDetermined,
                "Разрешение на уведомления ещё не запрошено.",
            ),
            (
                NotificationAuthorization::Provisional,
                "Разрешены тихие уведомления.",
            ),
            (
                NotificationAuthorization::Ephemeral,
                "Уведомления разрешены временно.",
            ),
            (
                NotificationAuthorization::Unknown,
                "Статус разрешения неизвестен. Обновите статус позже.",
            ),
        ] {
            let status = NotificationStatus {
                authorization,
                ..NotificationStatus::default()
            };
            assert_eq!(
                ProductUiState::notification_status_lines(&status)[0],
                expected
            );
        }

        for (alert_style, expected) in [
            (
                NotificationAlertStyle::Alert,
                "Стиль: предупреждения — остаются до закрытия.",
            ),
            (
                NotificationAlertStyle::Banner,
                "Стиль: баннеры — закрываются автоматически.",
            ),
            (
                NotificationAlertStyle::None,
                "Стиль: без всплывающих уведомлений.",
            ),
            (
                NotificationAlertStyle::NotQueried,
                "Стиль уведомлений ещё не проверен.",
            ),
            (
                NotificationAlertStyle::Unknown,
                "Стиль уведомлений неизвестен. Обновите статус позже.",
            ),
        ] {
            let status = NotificationStatus {
                alert_style,
                ..NotificationStatus::default()
            };
            assert_eq!(
                ProductUiState::notification_status_lines(&status)[2],
                expected
            );
        }
    }
}
