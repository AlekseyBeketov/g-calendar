//! Typed, legacy-compatible settings for the macOS product UI.

use std::collections::HashMap;

const APPEARANCE_KEY: &str = "appAppearance";
const CALENDAR_WEEK_START_KEY: &str = "calendarWeekStart";
const DEFAULT_FIRST_WEEKDAY: u32 = 2;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CalendarWeekStart {
    Sunday,
    System,
    #[default]
    Monday,
}

impl CalendarWeekStart {
    pub fn from_legacy_value(value: Option<&str>) -> Self {
        match value {
            Some("sunday") => Self::Sunday,
            Some("system") => Self::System,
            _ => Self::Monday,
        }
    }

    pub const fn legacy_value(self) -> &'static str {
        match self {
            Self::Monday => "monday",
            Self::Sunday => "sunday",
            Self::System => "system",
        }
    }

    /// Returns Foundation's weekday numbering: Sunday is 1 and Saturday is 7.
    pub fn first_weekday(self, system_first_weekday: u32) -> u32 {
        match self {
            Self::Sunday => 1,
            Self::Monday => 2,
            Self::System => {
                normalize_system_weekday(system_first_weekday).unwrap_or(DEFAULT_FIRST_WEEKDAY)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AppearancePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl AppearancePreference {
    pub fn from_legacy_value(value: Option<&str>) -> Self {
        match value {
            Some("Светлая") => Self::Light,
            Some("Тёмная") => Self::Dark,
            _ => Self::System,
        }
    }

    pub const fn legacy_value(self) -> &'static str {
        match self {
            Self::System => "Система",
            Self::Light => "Светлая",
            Self::Dark => "Тёмная",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AppPreferences {
    pub appearance: AppearancePreference,
    pub calendar_week_start: CalendarWeekStart,
}

impl AppPreferences {
    pub fn load(storage: &dyn AppPreferencesStorage) -> Self {
        Self {
            appearance: AppearancePreference::from_legacy_value(
                storage.string(APPEARANCE_KEY).as_deref(),
            ),
            calendar_week_start: CalendarWeekStart::from_legacy_value(
                storage.string(CALENDAR_WEEK_START_KEY).as_deref(),
            ),
        }
    }

    pub fn save(self, storage: &mut dyn AppPreferencesStorage) {
        storage.set_string(APPEARANCE_KEY, self.appearance.legacy_value());
        storage.set_string(
            CALENDAR_WEEK_START_KEY,
            self.calendar_week_start.legacy_value(),
        );
    }
}

/// Minimal persistence boundary so preference behavior can be tested without
/// reading or changing the user's actual macOS defaults.
pub trait AppPreferencesStorage {
    fn string(&self, key: &str) -> Option<String>;
    fn set_string(&mut self, key: &str, value: &str);
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MemoryAppPreferencesStorage {
    values: HashMap<String, String>,
}

impl MemoryAppPreferencesStorage {
    pub fn insert_raw(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.values.insert(key.into(), value.into());
    }
}

impl AppPreferencesStorage for MemoryAppPreferencesStorage {
    fn string(&self, key: &str) -> Option<String> {
        self.values.get(key).cloned()
    }

    fn set_string(&mut self, key: &str, value: &str) {
        self.values.insert(key.to_owned(), value.to_owned());
    }
}

/// Uses Foundation's autoupdating current calendar so `System` follows the
/// user's current regional preference, rather than a calendar time zone.
pub fn system_first_weekday() -> u32 {
    #[cfg(target_vendor = "apple")]
    {
        use objc2_foundation::NSCalendar;

        let value = NSCalendar::autoupdatingCurrentCalendar().firstWeekday();
        u32::try_from(value)
            .ok()
            .and_then(normalize_system_weekday)
            .unwrap_or(DEFAULT_FIRST_WEEKDAY)
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        DEFAULT_FIRST_WEEKDAY
    }
}

fn normalize_system_weekday(value: u32) -> Option<u32> {
    (1..=7).contains(&value).then_some(value)
}

#[cfg(target_vendor = "apple")]
pub struct MacOSUserDefaultsPreferences {
    defaults: Option<objc2::rc::Retained<objc2_foundation::NSUserDefaults>>,
}

#[cfg(target_vendor = "apple")]
impl Default for MacOSUserDefaultsPreferences {
    fn default() -> Self {
        Self {
            defaults: crate::runtime_paths::rust_user_defaults(),
        }
    }
}

#[cfg(target_vendor = "apple")]
impl AppPreferencesStorage for MacOSUserDefaultsPreferences {
    fn string(&self, key: &str) -> Option<String> {
        use objc2_foundation::NSString;

        let preference = NSString::from_str(key);
        let own = self
            .defaults
            .as_ref()
            .and_then(|defaults| defaults.stringForKey(&preference))
            .map(|value| value.to_string());
        if own.is_some() || key != APPEARANCE_KEY {
            return own;
        }
        // Only consult this one existing Swift setting, and only before the
        // user makes a Rust choice. Writes always target the Rust suite.
        use objc2::AnyThread;
        use objc2_foundation::NSUserDefaults;
        let swift_domain = NSString::from_str("com.alexbeketov.gcalendar");
        NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&swift_domain))
            .and_then(|defaults| defaults.stringForKey(&preference))
            .map(|value| value.to_string())
            .filter(|value| matches!(value.as_str(), "Система" | "Светлая" | "Тёмная"))
            .or_else(|| Some(AppearancePreference::Light.legacy_value().to_owned()))
    }

    fn set_string(&mut self, key: &str, value: &str) {
        use objc2::runtime::AnyObject;
        use objc2_foundation::NSString;

        let key = NSString::from_str(key);
        let value = NSString::from_str(value);
        let object: &AnyObject = value.as_ref();
        // SAFETY: `value` is an NSString, which is a valid UserDefaults value,
        // and `key` is an NSString containing the fixed app preference key.
        if let Some(defaults) = &self.defaults {
            unsafe { defaults.setObject_forKey(Some(object), &key) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AppPreferences, AppPreferencesStorage, AppearancePreference, CalendarWeekStart,
        MemoryAppPreferencesStorage,
    };

    #[test]
    fn defaults_match_the_existing_swift_settings() {
        let storage = MemoryAppPreferencesStorage::default();

        assert_eq!(AppPreferences::load(&storage), AppPreferences::default());
        assert_eq!(CalendarWeekStart::default(), CalendarWeekStart::Monday);
        assert_eq!(
            AppearancePreference::default(),
            AppearancePreference::System
        );
    }

    #[test]
    fn legacy_values_round_trip_without_changing_userdefaults_keys() {
        let mut storage = MemoryAppPreferencesStorage::default();
        let preferences = AppPreferences {
            appearance: AppearancePreference::Dark,
            calendar_week_start: CalendarWeekStart::Sunday,
        };

        preferences.save(&mut storage);

        assert_eq!(storage.string("appAppearance").as_deref(), Some("Тёмная"));
        assert_eq!(
            storage.string("calendarWeekStart").as_deref(),
            Some("sunday")
        );
        assert_eq!(AppPreferences::load(&storage), preferences);
    }

    #[test]
    fn unknown_legacy_values_fall_back_to_safe_defaults() {
        let mut storage = MemoryAppPreferencesStorage::default();
        storage.insert_raw("appAppearance", "rainbow");
        storage.insert_raw("calendarWeekStart", "friday");

        assert_eq!(AppPreferences::load(&storage), AppPreferences::default());
    }

    #[test]
    fn system_week_start_uses_valid_foundation_days_and_falls_back_to_monday() {
        assert_eq!(CalendarWeekStart::System.first_weekday(1), 1);
        assert_eq!(CalendarWeekStart::System.first_weekday(7), 7);
        assert_eq!(CalendarWeekStart::System.first_weekday(0), 2);
        assert_eq!(CalendarWeekStart::System.first_weekday(8), 2);
        assert_eq!(CalendarWeekStart::Sunday.first_weekday(2), 1);
        assert_eq!(CalendarWeekStart::Monday.first_weekday(1), 2);
    }
}
