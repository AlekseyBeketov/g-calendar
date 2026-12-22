//! Account-scoped preferences for automatic Calendar notifications.
//!
//! The file contains no Google payload or credential data. Writes replace the
//! profile JSON atomically so a crash cannot leave a partially written toggle.

use serde::{Deserialize, Serialize};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationPreferences {
    #[serde(default = "automatic_notifications_default")]
    pub automatic_notifications_enabled: bool,
}

const fn automatic_notifications_default() -> bool {
    true
}

impl Default for NotificationPreferences {
    fn default() -> Self {
        Self {
            automatic_notifications_enabled: automatic_notifications_default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NotificationPreferencesStoreError;

impl std::fmt::Display for NotificationPreferencesStoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("notification preferences persistence failure")
    }
}

impl std::error::Error for NotificationPreferencesStoreError {}

pub struct FileNotificationPreferencesStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileNotificationPreferencesStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn application_rest_profile(
        identity: Option<&str>,
    ) -> Result<Self, NotificationPreferencesStoreError> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(NotificationPreferencesStoreError)?;
        Self::under_application_support(&home, identity)
    }

    /// Stores the gws transport's local notification preference separately
    /// from every REST account profile.
    pub fn application_gws_profile(
        profile_namespace: &str,
    ) -> Result<Self, NotificationPreferencesStoreError> {
        if !is_account_namespace(profile_namespace) {
            return Err(NotificationPreferencesStoreError);
        }
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(NotificationPreferencesStoreError)?;
        Ok(Self::new(
            crate::runtime_paths::rust_support_root(&home)
                .join("gws")
                .join(profile_namespace)
                .join("notification-preferences.json"),
        ))
    }

    fn under_application_support(
        home: &Path,
        identity: Option<&str>,
    ) -> Result<Self, NotificationPreferencesStoreError> {
        if !home.is_absolute() {
            return Err(NotificationPreferencesStoreError);
        }
        let profile = match identity {
            Some(identity) if is_account_namespace(identity) => identity,
            Some(_) => return Err(NotificationPreferencesStoreError),
            None => "gws",
        };
        Ok(Self::new(
            crate::runtime_paths::rust_support_root(home)
                .join("rest")
                .join(profile)
                .join("notification-preferences.json"),
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> NotificationPreferences {
        let _guard = lock_unpoisoned(&self.lock);
        fs::read(&self.path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    pub fn load_or_import_legacy(&self, legacy_value: Option<bool>) -> NotificationPreferences {
        if let Some(preferences) = fs::read(&self.path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
        {
            return preferences;
        }
        let preferences = NotificationPreferences {
            automatic_notifications_enabled: legacy_value.unwrap_or(true),
        };
        if legacy_value.is_some() {
            let _ = self.save(preferences);
        }
        preferences
    }

    pub fn save(
        &self,
        preferences: NotificationPreferences,
    ) -> Result<(), NotificationPreferencesStoreError> {
        let _guard = lock_unpoisoned(&self.lock);
        let directory = parent_directory(&self.path);
        fs::create_dir_all(directory).map_err(|_| NotificationPreferencesStoreError)?;
        let data =
            serde_json::to_vec(&preferences).map_err(|_| NotificationPreferencesStoreError)?;
        let temporary = sibling_temporary_path(&self.path);
        let result = write_then_replace(&temporary, &self.path, &data);
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result.map_err(|_| NotificationPreferencesStoreError)
    }
}

/// Reads the former Swift UserDefaults Boolean only when no Rust profile file
/// exists. The key is profile-scoped, matching `AppMain.swift`.
pub fn legacy_automatic_notifications_enabled(identity: Option<&str>) -> Option<bool> {
    let key = legacy_automatic_notifications_key(identity)?;

    #[cfg(target_vendor = "apple")]
    {
        use objc2_foundation::NSString;

        let defaults = crate::runtime_paths::rust_user_defaults()?;
        let key = NSString::from_str(&key);
        if defaults.objectForKey(&key).is_some() {
            return Some(defaults.boolForKey(&key));
        }
        let legacy = crate::runtime_paths::swift_user_defaults()?;
        legacy.objectForKey(&key)?;
        Some(legacy.boolForKey(&key))
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = key;
        None
    }
}

fn legacy_automatic_notifications_key(identity: Option<&str>) -> Option<String> {
    let profile = match identity {
        Some(identity) if is_account_namespace(identity) => identity,
        Some(_) => return None,
        None => "gws",
    };
    Some(format!("automaticNotificationsEnabled.{profile}"))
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
    use super::{
        FileNotificationPreferencesStore, NotificationPreferences,
        NotificationPreferencesStoreError, is_account_namespace,
        legacy_automatic_notifications_key,
    };
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn test_directory(label: &str) -> PathBuf {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "g-calendar-notification-preferences-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn profiles_have_isolated_paths_and_default_to_swift_enabled_behavior() {
        let home = PathBuf::from("/users/tester");
        let first = "a".repeat(64);
        let second = "b".repeat(64);
        let first_store =
            FileNotificationPreferencesStore::under_application_support(&home, Some(&first))
                .unwrap();
        let second_store =
            FileNotificationPreferencesStore::under_application_support(&home, Some(&second))
                .unwrap();
        assert_ne!(first_store.path(), second_store.path());
        assert!(
            first_store
                .path()
                .ends_with(format!("{first}/notification-preferences.json"))
        );
        assert!(NotificationPreferences::default().automatic_notifications_enabled);
        assert!(
            FileNotificationPreferencesStore::under_application_support(&home, None)
                .unwrap()
                .path()
                .ends_with("gws/notification-preferences.json")
        );
    }

    #[test]
    fn save_and_load_are_profile_local_and_use_camel_case_json() {
        let directory = test_directory("round-trip");
        let first = FileNotificationPreferencesStore::new(directory.join("one/prefs.json"));
        let second = FileNotificationPreferencesStore::new(directory.join("two/prefs.json"));
        first
            .save(NotificationPreferences {
                automatic_notifications_enabled: false,
            })
            .unwrap();
        assert!(!first.load().automatic_notifications_enabled);
        assert!(second.load().automatic_notifications_enabled);
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(first.path()).unwrap()).unwrap();
        assert_eq!(value["automaticNotificationsEnabled"], false);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn malformed_payload_defaults_to_enabled_and_invalid_profiles_are_rejected() {
        let directory = test_directory("invalid");
        let store = FileNotificationPreferencesStore::new(directory.join("prefs.json"));
        fs::write(store.path(), b"not json").unwrap();
        assert!(store.load().automatic_notifications_enabled);
        assert!(!is_account_namespace("../gws"));
        assert!(
            FileNotificationPreferencesStore::under_application_support(
                Path::new("relative"),
                Some(&"a".repeat(64))
            )
            .is_err()
        );

        let blocker = directory.join("file-blocker");
        fs::write(&blocker, b"blocker").unwrap();
        let error = FileNotificationPreferencesStore::new(blocker.join("prefs.json"))
            .save(NotificationPreferences::default())
            .unwrap_err();
        assert_eq!(error, NotificationPreferencesStoreError);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_value_is_imported_once_without_overriding_profile_json() {
        let directory = test_directory("legacy");
        let store = FileNotificationPreferencesStore::new(directory.join("prefs.json"));
        assert!(
            !store
                .load_or_import_legacy(Some(false))
                .automatic_notifications_enabled
        );
        assert!(
            !store
                .load_or_import_legacy(Some(true))
                .automatic_notifications_enabled
        );
        let profile = "a".repeat(64);
        let expected = format!("automaticNotificationsEnabled.{profile}");
        assert_eq!(
            legacy_automatic_notifications_key(Some(&profile)).as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(
            legacy_automatic_notifications_key(None).as_deref(),
            Some("automaticNotificationsEnabled.gws")
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
