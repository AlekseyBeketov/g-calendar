pub mod automatic_notifications;
pub mod calendar_cache;
mod calendar_creator;
pub mod calendar_policy;
pub mod calendar_projection;
pub mod calendar_ranges;
pub mod diagnostics;
pub mod domain;
mod google_account_avatar;
pub mod google_credentials;
pub mod google_desktop_login;
pub mod google_diagnostics_adapter;
pub mod google_gws;
pub mod google_gws_service;
#[cfg(target_vendor = "apple")]
pub mod google_http_macos;
pub mod google_mutations;
pub mod google_oauth;
pub mod google_request;
pub mod google_runner;
pub mod google_service;
pub mod google_transport;
pub mod google_transport_runtime;
pub mod local_event_reminders;
pub mod local_task_metadata;
pub mod macos_login_item;
pub mod macos_notifications;
pub mod macos_preferences;
pub mod macos_timezone;
#[cfg(target_vendor = "apple")]
pub mod macos_updates;
#[cfg(target_vendor = "apple")]
pub mod macos_workspace_menu;
pub mod notification_preferences;
pub mod pagination;
pub mod product_ui;
pub mod refresh;
mod runtime_paths;
pub mod shortcut_preferences;
pub mod snapshot_acceptance;
pub mod snapshot_reducer;
pub mod snapshot_store;
pub mod task_keyboard;
pub mod task_ordering;
pub mod task_policy;
pub mod task_preferences;
pub mod task_preferences_store;
mod ui_controls;
mod ui_date_picker;
mod ui_dialog;
pub mod ui_icons;
pub mod ui_preferences;
pub mod ui_typography;
pub mod visual_demo;
pub mod workspace_snapshot;

#[cfg(target_vendor = "apple")]
pub mod app;
#[cfg(target_vendor = "apple")]
pub use app::CalendarApp;
