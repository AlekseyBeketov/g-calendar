//! Rust-only preferences suite retaining compatible Swift key and payload names.

#[cfg(target_vendor = "apple")]
use crate::google_transport::{GWS_EXECUTABLE_PATH_KEY, REQUESTED_GOOGLE_TRANSPORT_KEY};
use crate::google_transport::{
    GoogleTransportKind, GoogleTransportPreferences, GwsExecutablePreference,
};
use crate::shortcut_preferences::WorkspaceShortcutSettings;

#[cfg(target_vendor = "apple")]
const STOP_BORROWING_SWIFT_LOGIN_KEY: &str = "stopBorrowingSwiftLogin.v1";

#[cfg(target_vendor = "apple")]
pub(crate) fn swift_login_borrow_allowed() -> bool {
    use objc2_foundation::NSString;
    crate::runtime_paths::rust_user_defaults().is_some_and(|defaults| {
        !defaults.boolForKey(&NSString::from_str(STOP_BORROWING_SWIFT_LOGIN_KEY))
    })
}

#[cfg(target_vendor = "apple")]
pub(crate) fn stop_borrowing_swift_login() -> bool {
    use objc2_foundation::NSString;
    let Some(defaults) = crate::runtime_paths::rust_user_defaults() else {
        return false;
    };
    let flag = NSString::from_str(STOP_BORROWING_SWIFT_LOGIN_KEY);
    defaults.setBool_forKey(true, &flag);
    defaults.boolForKey(&flag)
}

const STARTUP_PREFERENCES_COMPLETED_KEY: &str = "initialPreferencesCompleted.v1";
const AUTOMATIC_UPDATES_ENABLED_KEY: &str = "automaticAppUpdatesEnabled";

/// Storage boundary for the final onboarding step and its update preference.
pub trait StartupPreferencesStorage {
    fn completed(&self) -> bool;
    fn automatic_updates_enabled(&self) -> bool;
    fn save_automatic_updates_enabled(&mut self, enabled: bool) -> bool;
    fn mark_completed(&mut self) -> bool;
}

/// Reads and writes the legacy startup preference keys in macOS UserDefaults.
#[derive(Default)]
pub struct LegacyStartupPreferencesStorage;

impl StartupPreferencesStorage for LegacyStartupPreferencesStorage {
    fn completed(&self) -> bool {
        #[cfg(target_vendor = "apple")]
        {
            use objc2_foundation::NSString;

            crate::runtime_paths::rust_user_defaults().is_some_and(|defaults| {
                defaults.boolForKey(&NSString::from_str(STARTUP_PREFERENCES_COMPLETED_KEY))
            })
        }

        #[cfg(not(target_vendor = "apple"))]
        {
            false
        }
    }

    fn automatic_updates_enabled(&self) -> bool {
        #[cfg(target_vendor = "apple")]
        {
            use objc2_foundation::NSString;

            let key = NSString::from_str(AUTOMATIC_UPDATES_ENABLED_KEY);
            crate::runtime_paths::rust_user_defaults()
                .is_some_and(|defaults| defaults.boolForKey(&key))
        }

        #[cfg(not(target_vendor = "apple"))]
        {
            true
        }
    }

    fn save_automatic_updates_enabled(&mut self, enabled: bool) -> bool {
        #[cfg(target_vendor = "apple")]
        {
            use objc2_foundation::NSString;

            let Some(defaults) = crate::runtime_paths::rust_user_defaults() else {
                return false;
            };
            defaults.setBool_forKey(enabled, &NSString::from_str(AUTOMATIC_UPDATES_ENABLED_KEY));
            true
        }

        #[cfg(not(target_vendor = "apple"))]
        {
            let _ = enabled;
            false
        }
    }

    fn mark_completed(&mut self) -> bool {
        #[cfg(target_vendor = "apple")]
        {
            use objc2_foundation::NSString;

            let Some(defaults) = crate::runtime_paths::rust_user_defaults() else {
                return false;
            };
            defaults.setBool_forKey(true, &NSString::from_str(STARTUP_PREFERENCES_COMPLETED_KEY));
            true
        }

        #[cfg(not(target_vendor = "apple"))]
        {
            false
        }
    }
}

/// Storage boundary for the legacy Google transport choice and optional gws
/// executable path.
pub trait GoogleTransportPreferencesStorage {
    fn load(&self) -> GoogleTransportPreferences;
    fn save_requested_transport(&mut self, transport: GoogleTransportKind) -> bool;
    fn save_gws_executable(&mut self, executable: &GwsExecutablePreference) -> bool;
}

/// Reads and writes the stable UserDefaults keys used by the Swift app.
#[derive(Default)]
pub struct LegacyGoogleTransportPreferencesStorage;

impl GoogleTransportPreferencesStorage for LegacyGoogleTransportPreferencesStorage {
    fn load(&self) -> GoogleTransportPreferences {
        legacy_google_transport_preferences()
    }

    fn save_requested_transport(&mut self, transport: GoogleTransportKind) -> bool {
        save_legacy_google_transport(transport)
    }

    fn save_gws_executable(&mut self, executable: &GwsExecutablePreference) -> bool {
        save_legacy_gws_executable(executable)
    }
}

/// Reads the old requested transport and executable path without resolving or
/// launching the configured program.
pub fn legacy_google_transport_preferences() -> GoogleTransportPreferences {
    #[cfg(target_vendor = "apple")]
    {
        use objc2_foundation::NSString;

        let Some(defaults) = crate::runtime_paths::rust_user_defaults() else {
            return GoogleTransportPreferences::default();
        };
        let transport_key = NSString::from_str(REQUESTED_GOOGLE_TRANSPORT_KEY);
        let path_key = NSString::from_str(GWS_EXECUTABLE_PATH_KEY);
        let transport = defaults
            .stringForKey(&transport_key)
            .map(|value| value.to_string());
        let executable_path = defaults
            .stringForKey(&path_key)
            .map(|value| value.to_string());
        GoogleTransportPreferences::from_user_defaults_values(
            transport.as_deref(),
            executable_path.as_deref(),
        )
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        GoogleTransportPreferences::default()
    }
}

/// Saves the requested transport using the legacy UserDefaults key.
pub fn save_legacy_google_transport(transport: GoogleTransportKind) -> bool {
    #[cfg(target_vendor = "apple")]
    {
        use objc2::runtime::AnyObject;
        use objc2_foundation::NSString;

        let Some(defaults) = crate::runtime_paths::rust_user_defaults() else {
            return false;
        };
        let key = NSString::from_str(REQUESTED_GOOGLE_TRANSPORT_KEY);
        let value = NSString::from_str(transport.as_user_defaults_value());
        let object: &AnyObject = value.as_ref();
        // SAFETY: `value` is an NSString containing one of the fixed transport
        // tags and `key` is the fixed legacy UserDefaults key.
        unsafe { defaults.setObject_forKey(Some(object), &key) };
        true
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = transport;
        false
    }
}

/// Saves or removes the configured gws path. Invalid values never reach
/// UserDefaults; executable availability is checked separately by the
/// resolver when the user explicitly selects gws.
pub fn save_legacy_gws_executable(executable: &GwsExecutablePreference) -> bool {
    if !executable.is_valid() {
        return false;
    }

    #[cfg(target_vendor = "apple")]
    {
        use objc2::runtime::AnyObject;
        use objc2_foundation::NSString;

        let Some(defaults) = crate::runtime_paths::rust_user_defaults() else {
            return false;
        };
        let key = NSString::from_str(GWS_EXECUTABLE_PATH_KEY);
        match executable {
            GwsExecutablePreference::Automatic => {
                defaults.removeObjectForKey(&key);
                true
            }
            GwsExecutablePreference::Configured(path) => {
                let Some(path) = path.to_str() else {
                    return false;
                };
                let value = NSString::from_str(path);
                let object: &AnyObject = value.as_ref();
                // SAFETY: `value` is a validated absolute filesystem path,
                // and `key` is the fixed legacy UserDefaults key.
                unsafe { defaults.setObject_forKey(Some(object), &key) };
                true
            }
            GwsExecutablePreference::InvalidConfiguredPath => false,
        }
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = executable;
        false
    }
}

/// Storage boundary for the local diagnostics preference.
pub trait DiagnosticsPreferencesStorage {
    fn enabled(&self) -> bool;
    fn save_enabled(&mut self, enabled: bool) -> bool;
}

/// The legacy macOS UserDefaults bridge used by the product application.
#[derive(Default)]
pub struct LegacyDiagnosticsPreferencesStorage;

impl DiagnosticsPreferencesStorage for LegacyDiagnosticsPreferencesStorage {
    fn enabled(&self) -> bool {
        legacy_diagnostics_enabled()
    }

    fn save_enabled(&mut self, enabled: bool) -> bool {
        save_legacy_diagnostics_enabled(enabled)
    }
}

const LEGACY_DIAGNOSTICS_ENABLED_KEY: &str = "diagnosticLoggingEnabled";

/// Reads the Swift diagnostics preference, whose registered default is true.
pub fn legacy_diagnostics_enabled() -> bool {
    #[cfg(target_vendor = "apple")]
    {
        use objc2_foundation::NSString;

        let Some(defaults) = crate::runtime_paths::rust_user_defaults() else {
            return false;
        };
        let key = NSString::from_str(LEGACY_DIAGNOSTICS_ENABLED_KEY);
        defaults
            .objectForKey(&key)
            .is_none_or(|_| defaults.boolForKey(&key))
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        true
    }
}

/// Persists the local diagnostics preference using its stable Swift key.
pub fn save_legacy_diagnostics_enabled(enabled: bool) -> bool {
    #[cfg(target_vendor = "apple")]
    {
        use objc2_foundation::NSString;

        let Some(defaults) = crate::runtime_paths::rust_user_defaults() else {
            return false;
        };
        let key = NSString::from_str(LEGACY_DIAGNOSTICS_ENABLED_KEY);
        defaults.setBool_forKey(enabled, &key);
        true
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = enabled;
        false
    }
}

/// Storage boundary for workspace shortcut preferences.
pub trait WorkspaceShortcutPreferencesStorage {
    fn load(&self) -> WorkspaceShortcutSettings;
    fn save(&mut self, settings: &WorkspaceShortcutSettings) -> bool;
}

/// The legacy macOS UserDefaults bridge used by the product application.
#[derive(Default)]
pub struct LegacyWorkspaceShortcutPreferencesStorage;

impl WorkspaceShortcutPreferencesStorage for LegacyWorkspaceShortcutPreferencesStorage {
    fn load(&self) -> WorkspaceShortcutSettings {
        legacy_workspace_shortcuts()
    }

    fn save(&mut self, settings: &WorkspaceShortcutSettings) -> bool {
        save_legacy_workspace_shortcuts(settings)
    }
}

#[cfg(target_vendor = "apple")]
const MAX_LEGACY_PREFERENCE_BYTES: usize = 1024 * 1024;

/// Reads the former Swift task preference payload for its account key.
///
/// The returned bytes still require typed JSON decoding at the preferences
/// store boundary. Credentials and other secrets are never read here.
pub fn legacy_task_preferences(identity: Option<&str>) -> Option<Vec<u8>> {
    let key = legacy_task_preferences_key(identity)?;

    #[cfg(target_vendor = "apple")]
    {
        use objc2_foundation::NSString;

        let defaults = crate::runtime_paths::rust_user_defaults()?;
        let key = NSString::from_str(&key);
        let data = defaults
            .dataForKey(&key)
            .or_else(|| crate::runtime_paths::swift_user_defaults()?.dataForKey(&key))?;
        if data.len() > MAX_LEGACY_PREFERENCE_BYTES {
            return None;
        }
        Some(data.to_vec())
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = key;
        None
    }
}

/// The Swift task view stored the selected layout under a separate defaults key.
pub fn legacy_task_presentation() -> Option<crate::task_policy::TaskWorkspacePresentation> {
    #[cfg(target_vendor = "apple")]
    {
        use objc2_foundation::NSString;
        let key = NSString::from_str("taskWorkspacePresentation");
        let value = crate::runtime_paths::swift_user_defaults()?.stringForKey(&key)?;
        match value.to_string().as_str() {
            "Список" => Some(crate::task_policy::TaskWorkspacePresentation::List),
            "Колонки" => Some(crate::task_policy::TaskWorkspacePresentation::Columns),
            _ => None,
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    None
}

/// Loads the previous Swift workspace shortcut settings from their stable
/// UserDefaults key. Unknown or invalid JSON is handled by the typed model.
pub fn legacy_workspace_shortcuts() -> WorkspaceShortcutSettings {
    #[cfg(target_vendor = "apple")]
    {
        use objc2_foundation::NSString;

        let Some(defaults) = crate::runtime_paths::rust_user_defaults() else {
            return WorkspaceShortcutSettings::default();
        };
        let key = NSString::from_str(WorkspaceShortcutSettings::STORAGE_KEY);
        let data = defaults
            .dataForKey(&key)
            .and_then(|data| (data.len() <= MAX_LEGACY_PREFERENCE_BYTES).then(|| data.to_vec()));
        WorkspaceShortcutSettings::load_json(data.as_deref())
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        WorkspaceShortcutSettings::default()
    }
}

/// Saves typed shortcut settings with the legacy Swift JSON shape and key.
pub fn save_legacy_workspace_shortcuts(settings: &WorkspaceShortcutSettings) -> bool {
    let Ok(data) = settings.save_json() else {
        return false;
    };

    #[cfg(target_vendor = "apple")]
    {
        use objc2::runtime::AnyObject;
        use objc2_foundation::{NSData, NSString};

        if data.len() > MAX_LEGACY_PREFERENCE_BYTES {
            return false;
        }
        let Some(defaults) = crate::runtime_paths::rust_user_defaults() else {
            return false;
        };
        let key = NSString::from_str(WorkspaceShortcutSettings::STORAGE_KEY);
        let value = NSData::with_bytes(&data);
        let object: &AnyObject = value.as_ref();
        // SAFETY: `value` is NSData containing this typed model's JSON, and
        // `key` is the fixed legacy preference key.
        unsafe { defaults.setObject_forKey(Some(object), &key) };
        true
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        false
    }
}

fn legacy_task_preferences_key(identity: Option<&str>) -> Option<String> {
    let profile = match identity {
        Some(identity) if is_account_namespace(identity) => identity,
        Some(_) => return None,
        None => "gws",
    };
    Some(format!("taskWorkspacePreferences.{profile}"))
}

fn is_account_namespace(identity: &str) -> bool {
    identity.len() == 64
        && identity
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::legacy_task_preferences_key;
    use crate::google_transport::{GWS_EXECUTABLE_PATH_KEY, REQUESTED_GOOGLE_TRANSPORT_KEY};

    #[test]
    fn transport_preferences_keep_the_legacy_swift_userdefaults_keys() {
        assert_eq!(REQUESTED_GOOGLE_TRANSPORT_KEY, "requestedGoogleTransport");
        assert_eq!(GWS_EXECUTABLE_PATH_KEY, "gwsExecutablePath");
    }

    #[test]
    fn legacy_defaults_key_matches_the_swift_profile_and_gws_fallback() {
        let identity = "a".repeat(64);
        let expected = format!("taskWorkspacePreferences.{identity}");
        assert_eq!(
            legacy_task_preferences_key(Some(&identity)).as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(
            legacy_task_preferences_key(None).as_deref(),
            Some("taskWorkspacePreferences.gws")
        );
        assert_eq!(legacy_task_preferences_key(Some("../bad")).as_deref(), None);
    }
}
