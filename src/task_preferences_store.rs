//! Account-scoped JSON persistence for task workspace preferences.
//!
//! The payload uses the same Codable keys as the former Swift model. Credentials
//! remain in Keychain; this file stores only task sorting and board order.

use crate::task_preferences::TaskWorkspacePreferences;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

/// Safe error boundary for preference persistence. Paths and file data are
/// deliberately excluded from its display text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TaskPreferencesStoreError;

impl std::fmt::Display for TaskPreferencesStoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("task preferences persistence failure")
    }
}

impl std::error::Error for TaskPreferencesStoreError {}

/// Stores a profile's non-secret task preferences as an atomically replaced
/// JSON file beneath Application Support.
pub struct FileTaskPreferencesStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileTaskPreferencesStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    /// Resolves `~/Library/Application Support/g-calendar-rust/rest/<profile>/task-preferences.json`.
    /// The legacy unconfigured/GWS preferences use the same `gws` namespace as
    /// the old `taskWorkspacePreferences.gws` UserDefaults key.
    pub fn application_rest_profile(
        identity: Option<&str>,
    ) -> Result<Self, TaskPreferencesStoreError> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(TaskPreferencesStoreError)?;
        Self::under_application_support(&home, identity)
    }

    /// Stores Rust gws task preferences beside the gws mutation journal,
    /// leaving every Google REST account profile independent.
    pub fn application_gws_profile(
        profile_namespace: &str,
    ) -> Result<Self, TaskPreferencesStoreError> {
        if !is_account_namespace(profile_namespace) {
            return Err(TaskPreferencesStoreError);
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(TaskPreferencesStoreError)?;
        Ok(Self::new(
            crate::runtime_paths::rust_support_root(&home)
                .join("gws")
                .join(profile_namespace)
                .join("task-preferences.json"),
        ))
    }

    fn under_application_support(
        home: &Path,
        identity: Option<&str>,
    ) -> Result<Self, TaskPreferencesStoreError> {
        if !home.is_absolute() {
            return Err(TaskPreferencesStoreError);
        }
        let profile = match identity {
            Some(identity) if is_account_namespace(identity) => identity,
            Some(_) => return Err(TaskPreferencesStoreError),
            None => "gws",
        };
        Ok(Self::new(
            crate::runtime_paths::rust_support_root(home)
                .join("rest")
                .join(profile)
                .join("task-preferences.json"),
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Missing and malformed legacy or current data use the same defaults as
    /// Swift's `TaskWorkspacePreferences.load`: an absent value never blocks
    /// access to the rest of the workspace.
    pub fn load(&self) -> TaskWorkspacePreferences {
        let _guard = lock_unpoisoned(&self.lock);
        fs::read(&self.path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    /// Imports the former Swift UserDefaults JSON payload only when the new
    /// profile file has no decodable value. A valid Rust profile always wins.
    pub fn load_or_import_legacy(&self, legacy_json: Option<&[u8]>) -> TaskWorkspacePreferences {
        self.load_or_import_legacy_with_presentation(legacy_json, None)
    }

    pub fn load_or_import_legacy_with_presentation(
        &self,
        legacy_json: Option<&[u8]>,
        legacy_presentation: Option<crate::task_policy::TaskWorkspacePresentation>,
    ) -> TaskWorkspacePreferences {
        if let Some(preferences) = fs::read(&self.path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
        {
            return preferences;
        }
        let imported: Option<TaskWorkspacePreferences> =
            legacy_json.and_then(|data| serde_json::from_slice(data).ok());
        let should_save = imported.is_some() || legacy_presentation.is_some();
        let mut preferences = imported.unwrap_or_default();
        if let Some(presentation) = legacy_presentation {
            preferences.set_presentation(presentation);
        }
        if should_save {
            let _ = self.save(&preferences);
        }
        preferences
    }

    /// Serializes and atomically replaces this profile's preferences.
    pub fn save(
        &self,
        preferences: &TaskWorkspacePreferences,
    ) -> Result<(), TaskPreferencesStoreError> {
        let _guard = lock_unpoisoned(&self.lock);
        let directory = parent_directory(&self.path);
        fs::create_dir_all(directory).map_err(|_| TaskPreferencesStoreError)?;
        let data = serde_json::to_vec(preferences).map_err(|_| TaskPreferencesStoreError)?;
        let temporary_path = sibling_temporary_path(&self.path);
        let write_result = write_then_replace(&temporary_path, &self.path, &data);
        if write_result.is_err() {
            let _ = fs::remove_file(&temporary_path);
        }
        write_result.map_err(|_| TaskPreferencesStoreError)
    }
}

fn is_account_namespace(identity: &str) -> bool {
    identity.len() == 64
        && identity
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn sibling_temporary_path(destination: &Path) -> PathBuf {
    let name = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let sequence = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
    parent_directory(destination).join(format!(".{name}.{}.{}.tmp", std::process::id(), sequence))
}

fn write_then_replace(temporary: &Path, destination: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)?;
    file.write_all(data)?;
    drop(file);
    fs::rename(temporary, destination)
}

fn lock_unpoisoned<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::{FileTaskPreferencesStore, TaskPreferencesStoreError, is_account_namespace};
    use crate::task_ordering::TaskSortMode;
    use crate::task_preferences::TaskWorkspacePreferences;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn test_directory(label: &str) -> PathBuf {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "g-calendar-task-preferences-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn separate_swift_presentation_imports_without_board_json_but_never_overrides_rust() {
        use crate::task_policy::TaskWorkspacePresentation::{Columns, List};
        let directory = test_directory("swift-layout");
        let store = FileTaskPreferencesStore::new(directory.join("preferences.json"));
        assert_eq!(
            store
                .load_or_import_legacy_with_presentation(None, Some(Columns))
                .presentation(),
            Columns
        );
        assert_eq!(
            store
                .load_or_import_legacy_with_presentation(None, Some(List))
                .presentation(),
            Columns
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn application_path_is_scoped_to_the_valid_account_namespace() {
        let home = PathBuf::from("/users/tester");
        let identity = "a".repeat(64);
        let store =
            FileTaskPreferencesStore::under_application_support(&home, Some(&identity)).unwrap();
        assert_eq!(
            store.path(),
            crate::runtime_paths::rust_support_root(&home)
                .join("rest")
                .join(identity)
                .join("task-preferences.json")
        );

        let unconfigured =
            FileTaskPreferencesStore::under_application_support(&home, None).unwrap();
        assert_eq!(
            unconfigured.path(),
            crate::runtime_paths::rust_support_root(&home).join("rest/gws/task-preferences.json")
        );
        assert!(
            FileTaskPreferencesStore::under_application_support(
                PathBuf::from("relative-home").as_path(),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn invalid_account_namespaces_are_rejected_before_path_construction() {
        for invalid in [
            "",
            "../gws",
            &"A".repeat(64),
            &"a".repeat(63),
            &"g".repeat(64),
        ] {
            assert!(!is_account_namespace(invalid));
            assert!(
                FileTaskPreferencesStore::under_application_support(
                    Path::new("/users/tester"),
                    Some(invalid)
                )
                .is_err()
            );
        }
        assert!(is_account_namespace(&"0f".repeat(32)));
    }

    #[test]
    fn round_trip_and_legacy_payload_preserve_swift_codable_keys() {
        let directory = test_directory("round-trip");
        let store = FileTaskPreferencesStore::new(directory.join("preferences.json"));
        let mut preferences = TaskWorkspacePreferences::default();
        preferences.set_sort_mode("board-a", TaskSortMode::Title);
        preferences.set_all_tasks_sort_mode(TaskSortMode::Date);
        store.save(&preferences).unwrap();
        assert_eq!(store.load(), preferences);

        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(store.path()).unwrap()).unwrap();
        assert_eq!(value["sortModes"]["board-a"], "title");
        assert_eq!(value["allTasksSortMode"], "date");
        assert!(value.get("boardOrder").is_some());
        assert!(value.get("sort_modes").is_none());

        // Swift persisted these as JSON Data in UserDefaults. Older payloads
        // omitted `allTasksSortMode`; the model supplies its legacy default.
        fs::write(
            store.path(),
            br#"{"sortModes":{"board-a":"title"},"boardOrder":["board-a"]}"#,
        )
        .unwrap();
        let legacy = store.load();
        assert_eq!(legacy.sort_mode("board-a"), TaskSortMode::Title);
        assert_eq!(legacy.unified_sort_mode(), TaskSortMode::Title);
        assert_eq!(legacy.board_order(), ["board-a"]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn missing_and_damaged_files_fall_back_to_default_preferences() {
        let directory = test_directory("fallback");
        let store = FileTaskPreferencesStore::new(directory.join("preferences.json"));
        assert_eq!(store.load(), TaskWorkspacePreferences::default());

        fs::write(store.path(), b"not json; never included in the error").unwrap();
        assert_eq!(store.load(), TaskWorkspacePreferences::default());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_defaults_payload_is_imported_once_without_overriding_profile_data() {
        let directory = test_directory("legacy-import");
        let store = FileTaskPreferencesStore::new(directory.join("preferences.json"));
        let legacy = br#"{"sortModes":{"board-a":"title"},"boardOrder":["board-a"]}"#;
        let imported = store.load_or_import_legacy(Some(legacy));
        assert_eq!(imported.sort_mode("board-a"), TaskSortMode::Title);
        assert_eq!(store.load(), imported);

        let mut current = TaskWorkspacePreferences::default();
        current.set_all_tasks_sort_mode(TaskSortMode::Date);
        store.save(&current).unwrap();
        let loaded = store.load_or_import_legacy(Some(legacy));
        assert_eq!(loaded, current);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn write_errors_are_generic_and_do_not_disclose_path_or_payload() {
        let directory = test_directory("error");
        let blocker = directory.join("not-a-directory");
        fs::write(&blocker, b"blocker-secret").unwrap();
        let sensitive_path = blocker.join("preferences.json");
        let store = FileTaskPreferencesStore::new(&sensitive_path);
        let mut preferences = TaskWorkspacePreferences::default();
        preferences.set_sort_mode("private-board-id", TaskSortMode::Title);

        let error = store.save(&preferences).unwrap_err();
        assert_eq!(error, TaskPreferencesStoreError);
        let display = error.to_string();
        assert!(!display.contains(sensitive_path.to_string_lossy().as_ref()));
        assert!(!display.contains("private-board-id"));
        assert!(!display.contains("blocker-secret"));
        fs::remove_dir_all(directory).unwrap();
    }
}
