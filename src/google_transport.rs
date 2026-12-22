//! Explicit Google transport preferences shared by the product shell and
//! macOS preference bridge.
//!
//! The transport choice is opt-in for `gws`: missing or malformed stored
//! values select direct REST, while a stored `gws` choice remains `gws` even
//! when its executable setting is invalid or unavailable. Callers must report
//! that setup error instead of silently switching transports.

use std::path::{Path, PathBuf};

pub const REQUESTED_GOOGLE_TRANSPORT_KEY: &str = "requestedGoogleTransport";
pub const GWS_EXECUTABLE_PATH_KEY: &str = "gwsExecutablePath";
const MAX_GWS_EXECUTABLE_PATH_BYTES: usize = 4096;

/// A user's explicitly selected Google data transport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GoogleTransportKind {
    /// Direct Google Calendar and Tasks REST APIs. This is the fresh-install
    /// and malformed-preference default.
    #[default]
    Rest,
    /// The optional locally installed `gws` executable.
    Gws,
}

impl GoogleTransportKind {
    pub const fn as_user_defaults_value(self) -> &'static str {
        match self {
            Self::Rest => "rest",
            Self::Gws => "gws",
        }
    }

    pub fn from_user_defaults_value(value: Option<&str>) -> Self {
        match value {
            Some("gws") => Self::Gws,
            _ => Self::Rest,
        }
    }
}

/// The user's optional executable setting for the `gws` transport.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GwsExecutablePreference {
    /// Resolve only the documented safe candidates; never search `PATH`.
    #[default]
    Automatic,
    /// A validated absolute executable path from UserDefaults or Settings.
    Configured(PathBuf),
    /// An existing explicit setting was malformed. This remains an error so
    /// the resolver cannot silently fall back to another executable.
    InvalidConfiguredPath,
}

impl GwsExecutablePreference {
    /// Parses the legacy string preference. Empty values request candidate
    /// resolution; nonempty invalid values stay invalid instead of falling
    /// back to the automatic candidates.
    pub fn from_user_defaults_value(value: Option<&str>) -> Self {
        let Some(value) = value else {
            return Self::Automatic;
        };
        if value.trim().is_empty() {
            return Self::Automatic;
        }
        if value.len() > MAX_GWS_EXECUTABLE_PATH_BYTES {
            return Self::InvalidConfiguredPath;
        }

        let path = PathBuf::from(value);
        if !path.is_absolute() || contains_nul(&path) {
            return Self::InvalidConfiguredPath;
        }
        Self::Configured(path)
    }

    pub fn as_user_defaults_value(&self) -> Option<&str> {
        match self {
            Self::Automatic => None,
            Self::Configured(path) if self.is_valid() => path.to_str(),
            Self::Configured(_) => None,
            Self::InvalidConfiguredPath => None,
        }
    }

    pub fn is_valid(&self) -> bool {
        match self {
            Self::Automatic => true,
            Self::Configured(path) => {
                path.is_absolute()
                    && path.to_string_lossy().len() <= MAX_GWS_EXECUTABLE_PATH_BYTES
                    && !contains_nul(path)
            }
            Self::InvalidConfiguredPath => false,
        }
    }

    pub fn from_configured_path(value: Option<&str>) -> Result<Self, GwsExecutablePathError> {
        let preference = Self::from_user_defaults_value(value);
        if matches!(preference, Self::InvalidConfiguredPath) {
            Err(GwsExecutablePathError)
        } else {
            Ok(preference)
        }
    }
}

/// A syntactically invalid gws path supplied by Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GwsExecutablePathError;

impl std::fmt::Display for GwsExecutablePathError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("gws executable path must be an absolute path")
    }
}

impl std::error::Error for GwsExecutablePathError {}

/// Settings persisted by the old Swift app and loaded by Rust.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoogleTransportPreferences {
    requested_transport: GoogleTransportKind,
    gws_executable: GwsExecutablePreference,
}

impl GoogleTransportPreferences {
    pub fn from_user_defaults_values(
        requested_transport: Option<&str>,
        gws_executable_path: Option<&str>,
    ) -> Self {
        Self {
            requested_transport: GoogleTransportKind::from_user_defaults_value(requested_transport),
            gws_executable: GwsExecutablePreference::from_user_defaults_value(gws_executable_path),
        }
    }

    pub const fn requested_transport(&self) -> GoogleTransportKind {
        self.requested_transport
    }

    pub fn gws_executable(&self) -> &GwsExecutablePreference {
        &self.gws_executable
    }

    pub fn set_requested_transport(&mut self, transport: GoogleTransportKind) {
        self.requested_transport = transport;
    }

    pub fn set_gws_executable_path(
        &mut self,
        value: Option<&str>,
    ) -> Result<(), GwsExecutablePathError> {
        self.gws_executable = GwsExecutablePreference::from_configured_path(value)?;
        Ok(())
    }
}

fn contains_nul(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().contains(&0)
    }

    #[cfg(not(unix))]
    {
        path.to_string_lossy().contains('\0')
    }
}

#[cfg(test)]
mod tests {
    use super::{GoogleTransportKind, GoogleTransportPreferences, GwsExecutablePreference};
    use std::path::PathBuf;

    #[test]
    fn missing_transport_preference_defaults_to_rest_and_automatic_path() {
        let preferences = GoogleTransportPreferences::from_user_defaults_values(None, None);

        assert_eq!(preferences.requested_transport(), GoogleTransportKind::Rest);
        assert_eq!(
            preferences.gws_executable(),
            &GwsExecutablePreference::Automatic
        );
    }

    #[test]
    fn only_explicit_gws_value_selects_the_optional_transport() {
        for value in [None, Some(""), Some("unknown"), Some("REST")] {
            assert_eq!(
                GoogleTransportKind::from_user_defaults_value(value),
                GoogleTransportKind::Rest
            );
        }
        assert_eq!(
            GoogleTransportKind::from_user_defaults_value(Some("gws")),
            GoogleTransportKind::Gws
        );
    }

    #[test]
    fn invalid_explicit_gws_path_does_not_change_transport_or_enable_fallback() {
        let preferences =
            GoogleTransportPreferences::from_user_defaults_values(Some("gws"), Some("gws"));

        assert_eq!(preferences.requested_transport(), GoogleTransportKind::Gws);
        assert_eq!(
            preferences.gws_executable(),
            &GwsExecutablePreference::InvalidConfiguredPath
        );
    }

    #[test]
    fn blank_configured_path_uses_safe_candidate_resolution() {
        for value in [Some(""), Some(" \t\n ")] {
            assert_eq!(
                GwsExecutablePreference::from_user_defaults_value(value),
                GwsExecutablePreference::Automatic
            );
        }
    }

    #[test]
    fn only_absolute_nul_free_paths_are_accepted_from_settings() {
        let valid = GwsExecutablePreference::from_configured_path(Some("/opt/tools/gws")).unwrap();
        assert_eq!(
            valid,
            GwsExecutablePreference::Configured(PathBuf::from("/opt/tools/gws"))
        );
        assert!(GwsExecutablePreference::from_configured_path(Some("gws")).is_err());
        assert!(GwsExecutablePreference::from_configured_path(Some("/opt/gws\0extra")).is_err());
        assert!(
            GwsExecutablePreference::from_configured_path(Some(&format!("/{}", "g".repeat(4096))))
                .is_err()
        );
    }

    #[test]
    fn invalid_path_edit_preserves_the_previous_typed_preference() {
        let mut preferences = GoogleTransportPreferences::default();
        preferences
            .set_gws_executable_path(Some("/opt/tools/gws"))
            .unwrap();

        assert!(
            preferences
                .set_gws_executable_path(Some("relative/gws"))
                .is_err()
        );
        assert_eq!(
            preferences.gws_executable(),
            &GwsExecutablePreference::Configured(PathBuf::from("/opt/tools/gws"))
        );
    }
}
