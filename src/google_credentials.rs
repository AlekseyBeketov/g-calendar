//! Account-scoped Google credentials and macOS Keychain storage.
//!
//! The Rust-owned service is separate; a read-only adapter can borrow the
//! legacy Swift credential without copying or changing it.

use crate::diagnostics::{
    DiagnosticsLogger, KeychainDiagnosticFailure, KeychainDiagnosticStage as Stage,
    KeychainItemKind,
};
use crate::google_oauth::{
    GOOGLE_AUTH_URI, GOOGLE_TOKEN_URI, GoogleOAuthClientConfiguration, GoogleOAuthEndpoint,
};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

pub const GOOGLE_KEYCHAIN_SERVICE: &str = "com.alexbeketov.gcalendar.google-rest";
const RUST_GOOGLE_KEYCHAIN_SERVICE: &str = "com.alexbeketov.gcalendar.rust.google-rest";
pub const CONFIGURATION_ACCOUNT: &str = "configuration";
pub const CREDENTIAL_ACCOUNT: &str = "credential";

const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

/// Safe error surface for Keychain access. It never includes item names,
/// payload bytes, tokens, or the Security framework's diagnostic text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GoogleCredentialStoreError {
    Authentication,
    Unavailable,
}

impl fmt::Display for GoogleCredentialStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Authentication => formatter.write_str("Google credentials are invalid"),
            Self::Unavailable => formatter.write_str("Google credential storage is unavailable"),
        }
    }
}

impl std::error::Error for GoogleCredentialStoreError {}

/// Secret storage boundary. Production uses the macOS Keychain; tests inject
/// `MemorySecretStore` and do not touch the user's account or Google services.
pub trait SecretStoring: Send + Sync {
    fn read(&self, account: &str) -> Result<Option<Vec<u8>>, GoogleCredentialStoreError>;
    fn write(&self, account: &str, value: Option<&[u8]>) -> Result<(), GoogleCredentialStoreError>;
}

#[derive(Default)]
pub struct MemorySecretStore {
    values: Mutex<HashMap<String, Vec<u8>>>,
}

impl SecretStoring for MemorySecretStore {
    fn read(&self, account: &str) -> Result<Option<Vec<u8>>, GoogleCredentialStoreError> {
        Ok(self
            .values
            .lock()
            .map_err(|_| GoogleCredentialStoreError::Unavailable)?
            .get(account)
            .cloned())
    }

    fn write(&self, account: &str, value: Option<&[u8]>) -> Result<(), GoogleCredentialStoreError> {
        let mut values = self
            .values
            .lock()
            .map_err(|_| GoogleCredentialStoreError::Unavailable)?;
        if let Some(value) = value {
            values.insert(account.to_owned(), value.to_vec());
        } else {
            values.remove(account);
        }
        Ok(())
    }
}

trait GenericPasswordKeychain: Send + Sync {
    fn read(&self, service: &str, account: &str) -> Result<Vec<u8>, KeychainError>;
    fn write(&self, service: &str, account: &str, value: &[u8]) -> Result<(), KeychainError>;
    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum KeychainError {
    NotFound,
    Unavailable { stage: Stage, status: i32 },
}

#[derive(Default)]
struct SystemGenericPasswordKeychain;

impl SystemGenericPasswordKeychain {
    /// Explicitly target the user-domain default *file-based* Keychain. No
    /// access-group entitlements, data-protection fallback, or global Keychain
    /// changes are involved. A missing/locked Keychain fails closed.
    fn user_keychain() -> Result<security_framework::os::macos::keychain::SecKeychain, KeychainError>
    {
        use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};
        SecKeychain::default_for_domain(SecPreferencesDomain::User).map_err(|error| {
            KeychainError::Unavailable {
                stage: Stage::OpenUserKeychain,
                status: error.code(),
            }
        })
    }

    fn failure(stage: Stage, status: i32) -> KeychainError {
        if status == ERR_SEC_ITEM_NOT_FOUND {
            KeychainError::NotFound
        } else {
            KeychainError::Unavailable { stage, status }
        }
    }
}

impl GenericPasswordKeychain for SystemGenericPasswordKeychain {
    fn read(&self, service: &str, account: &str) -> Result<Vec<u8>, KeychainError> {
        let keychain = Self::user_keychain()?;
        keychain
            .find_generic_password(service, account)
            .map(|(data, _)| data.as_ref().to_vec())
            .map_err(|error| Self::failure(Stage::Read, error.code()))
    }

    fn write(&self, service: &str, account: &str, value: &[u8]) -> Result<(), KeychainError> {
        let keychain = Self::user_keychain()?;
        match keychain.find_generic_password(service, account) {
            // Modify only this exact item, preserving its existing ACL.
            Ok((_, mut item)) => item.set_password(value),
            // SecKeychainAddGenericPassword creates the standard macOS ACL:
            // the creating app is trusted for sensitive operations; other apps
            // need the user's authorization. Never grant broad access or sync.
            Err(error) if error.code() == ERR_SEC_ITEM_NOT_FOUND => {
                keychain.add_generic_password(service, account, value)
            }
            // Never replace an inaccessible item or search other keychains.
            Err(error) => {
                return Err(KeychainError::Unavailable {
                    stage: Stage::ReadBeforeWrite,
                    status: error.code(),
                });
            }
        }
        .map_err(|error| KeychainError::Unavailable {
            stage: Stage::AddOrUpdate,
            status: error.code(),
        })
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        use core_foundation::base::TCFType;
        use security_framework_sys::keychain_item::SecKeychainItemDelete;
        let keychain = Self::user_keychain()?;
        let (_, item) = keychain
            .find_generic_password(service, account)
            .map_err(|error| Self::failure(Stage::Delete, error.code()))?;
        // The safe wrapper discards OSStatus. The referenced item stays alive
        // for the duration of this call and belongs to the exact user keychain.
        let status = unsafe { SecKeychainItemDelete(item.as_concrete_TypeRef()) };
        if status == 0 {
            Ok(())
        } else {
            Err(Self::failure(Stage::Delete, status))
        }
    }
}

/// Debug-only, synthetic Keychain probe. Never uses the normal service or
/// account, never loads the user's data, and cleans up its unique fake item.
#[cfg(debug_assertions)]
pub fn run_keychain_self_test(output: &std::path::Path) -> std::io::Result<()> {
    use ring::rand::{SecureRandom, SystemRandom};
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut report = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(output)?;
    let mut nonce = [0u8; 16];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| std::io::Error::other("random unavailable"))?;
    let service = format!(
        "com.alexbeketov.gcalendar.synthetic-probe.{}",
        nonce.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
    let account = "synthetic-only";
    let value = b"synthetic-nonsecret";
    let keychain = SystemGenericPasswordKeychain;

    fn error_status(error: KeychainError) -> (&'static str, i32) {
        match error {
            KeychainError::NotFound => ("notFound", ERR_SEC_ITEM_NOT_FOUND),
            KeychainError::Unavailable { stage, status } => (stage.as_str(), status),
        }
    }

    match keychain.write(&service, account, value) {
        Err(error) => {
            let (stage, status) = error_status(error);
            writeln!(report, "write stage={stage} status={status}")?;
        }
        Ok(()) => {
            // Complete cleanup before any file I/O can fail.
            let read = keychain.read(&service, account);
            let mut deleted = keychain.delete(&service, account);
            if deleted.is_err() {
                deleted = keychain.delete(&service, account);
            }
            writeln!(report, "write status=0")?;
            match read {
                Ok(data) => writeln!(report, "read status=0 matched={}", data == value)?,
                Err(error) => {
                    let (stage, status) = error_status(error);
                    writeln!(report, "read stage={stage} status={status}")?;
                }
            }
            let removed = matches!(
                keychain.read(&service, account),
                Err(KeychainError::NotFound)
            );
            match deleted {
                Ok(()) | Err(KeychainError::NotFound) => {
                    writeln!(report, "cleanup status=0 absent={removed}")?
                }
                Err(error) => {
                    let (stage, status) = error_status(error);
                    writeln!(report, "cleanup stage={stage} status={status}")?;
                }
            }
        }
    }
    Ok(())
}

/// Writable Rust Keychain adapter: no key in the Swift service can be changed.
pub struct GoogleKeychainSecretStore {
    keychain: Arc<dyn GenericPasswordKeychain>,
    diagnostics: Option<Arc<DiagnosticsLogger>>,
}

impl Default for GoogleKeychainSecretStore {
    fn default() -> Self {
        Self {
            keychain: Arc::new(SystemGenericPasswordKeychain),
            diagnostics: None,
        }
    }
}

impl GoogleKeychainSecretStore {
    pub(crate) fn with_diagnostics(diagnostics: Option<Arc<DiagnosticsLogger>>) -> Self {
        Self {
            diagnostics,
            ..Self::default()
        }
    }

    fn report_failure(&self, account: &str, error: KeychainError) -> GoogleCredentialStoreError {
        if let (Some(logger), KeychainError::Unavailable { stage, status }) =
            (&self.diagnostics, error)
        {
            let item = match account {
                CONFIGURATION_ACCOUNT => KeychainItemKind::Configuration,
                CREDENTIAL_ACCOUNT => KeychainItemKind::Credential,
                account if account.starts_with("profile.") => KeychainItemKind::ArchivedProfile,
                _ => KeychainItemKind::Other,
            };
            logger.record_keychain_failure(KeychainDiagnosticFailure {
                stage,
                item,
                status,
            });
        }
        GoogleCredentialStoreError::Unavailable
    }

    #[cfg(test)]
    fn with_keychain(keychain: impl GenericPasswordKeychain + 'static) -> Self {
        Self {
            keychain: Arc::new(keychain),
            diagnostics: None,
        }
    }
}

impl SecretStoring for GoogleKeychainSecretStore {
    fn read(&self, account: &str) -> Result<Option<Vec<u8>>, GoogleCredentialStoreError> {
        match self.keychain.read(RUST_GOOGLE_KEYCHAIN_SERVICE, account) {
            Ok(value) => Ok(Some(value)),
            Err(KeychainError::NotFound) => Ok(None),
            Err(error) => Err(self.report_failure(account, error)),
        }
    }

    fn write(&self, account: &str, value: Option<&[u8]>) -> Result<(), GoogleCredentialStoreError> {
        match value {
            Some(value) => self
                .keychain
                .write(RUST_GOOGLE_KEYCHAIN_SERVICE, account, value)
                .map_err(|error| self.report_failure(account, error)),
            None => match self.keychain.delete(RUST_GOOGLE_KEYCHAIN_SERVICE, account) {
                Ok(()) | Err(KeychainError::NotFound) => Ok(()),
                Err(error) => Err(self.report_failure(account, error)),
            },
        }
    }
}

/// Account-preview-only reader for the two existing Swift records. Keep
/// numeric OSStatus evidence separate from production credential errors.
pub(crate) struct ReadOnlyPreviewKeychain {
    report_status: bool,
}

impl ReadOnlyPreviewKeychain {
    pub(crate) const fn new(report_status: bool) -> Self {
        Self { report_status }
    }
}

impl SecretStoring for ReadOnlyPreviewKeychain {
    fn read(&self, account: &str) -> Result<Option<Vec<u8>>, GoogleCredentialStoreError> {
        use security_framework::passwords::{PasswordOptions, generic_password};
        let phase = match account {
            CONFIGURATION_ACCOUNT => "configuration",
            CREDENTIAL_ACCOUNT => "credential",
            _ => return Err(GoogleCredentialStoreError::Unavailable),
        };
        match generic_password(PasswordOptions::new_generic_password(
            GOOGLE_KEYCHAIN_SERVICE,
            account,
        )) {
            Ok(value) => {
                if self.report_status {
                    eprintln!("g-calendar account preview: keychain-{phase}=0");
                }
                Ok(Some(value))
            }
            Err(error) => {
                let status = error.code();
                if self.report_status {
                    eprintln!("g-calendar account preview: keychain-{phase}={status}");
                }
                if status == ERR_SEC_ITEM_NOT_FOUND {
                    Ok(None)
                } else {
                    Err(GoogleCredentialStoreError::Unavailable)
                }
            }
        }
    }

    fn write(
        &self,
        _account: &str,
        _value: Option<&[u8]>,
    ) -> Result<(), GoogleCredentialStoreError> {
        Err(GoogleCredentialStoreError::Unavailable)
    }
}

/// Stable account namespace shared with `WorkspaceTransportContext.namespace`.
pub fn account_namespace(client_id: &str, subject: &str) -> String {
    let input = format!("{client_id}\0{subject}");
    digest(&SHA256, input.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn base_scopes() -> Vec<String> {
    GoogleOAuthEndpoint::scopes()
        .iter()
        .map(|scope| (*scope).to_owned())
        .collect()
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct GoogleOAuthCredential {
    #[serde(rename = "clientID")]
    pub client_id: String,
    pub subject: String,
    #[serde(rename = "refreshToken")]
    pub refresh_token: String,
    #[serde(rename = "grantedScopes", default = "base_scopes")]
    pub granted_scopes: Vec<String>,
}

impl fmt::Debug for GoogleOAuthCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleOAuthCredential")
            .field("client_id", &self.client_id)
            .field("subject", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .field("granted_scopes", &self.granted_scopes)
            .finish()
    }
}

impl GoogleOAuthCredential {
    pub fn new(client_id: String, subject: String, refresh_token: String) -> Self {
        Self {
            client_id,
            subject,
            refresh_token,
            granted_scopes: base_scopes(),
        }
    }

    pub fn validate_for(&self, configuration: &GoogleOAuthClientConfiguration) -> bool {
        self.client_id == configuration.client_id()
            && !self.subject.is_empty()
            && !self.refresh_token.is_empty()
            && GoogleOAuthEndpoint::scopes()
                .iter()
                .all(|scope| self.granted_scopes.iter().any(|granted| granted == scope))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct GoogleOAuthProfile {
    pub configuration: GoogleOAuthClientConfiguration,
    pub credential: GoogleOAuthCredential,
}

impl fmt::Debug for GoogleOAuthProfile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleOAuthProfile")
            .field("configuration", &self.configuration)
            .field("credential", &self.credential)
            .finish()
    }
}

#[derive(Deserialize, Serialize)]
struct StoredOAuthClientConfiguration {
    #[serde(rename = "clientID")]
    client_id: String,
    #[serde(
        rename = "clientSecret",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    client_secret: Option<String>,
}

impl StoredOAuthClientConfiguration {
    fn from_configuration(configuration: &GoogleOAuthClientConfiguration) -> Self {
        Self {
            client_id: configuration.client_id().to_owned(),
            client_secret: configuration.client_secret().map(str::to_owned),
        }
    }

    fn into_configuration(
        self,
    ) -> Result<GoogleOAuthClientConfiguration, GoogleCredentialStoreError> {
        let installed = serde_json::json!({
            "client_id": self.client_id,
            "client_secret": self.client_secret,
            "auth_uri": GOOGLE_AUTH_URI,
            "token_uri": GOOGLE_TOKEN_URI,
            "redirect_uris": ["http://localhost"]
        });
        let data = serde_json::to_vec(&serde_json::json!({"installed": installed}))
            .map_err(|_| GoogleCredentialStoreError::Authentication)?;
        GoogleOAuthClientConfiguration::imported(&data)
            .map_err(|_| GoogleCredentialStoreError::Authentication)
    }
}

#[derive(Deserialize, Serialize)]
struct StoredGoogleOAuthProfile {
    configuration: StoredOAuthClientConfiguration,
    credential: GoogleOAuthCredential,
}

impl GoogleOAuthProfile {
    fn encode(&self) -> Result<Vec<u8>, GoogleCredentialStoreError> {
        serde_json::to_vec(&StoredGoogleOAuthProfile {
            configuration: StoredOAuthClientConfiguration::from_configuration(&self.configuration),
            credential: self.credential.clone(),
        })
        .map_err(|_| GoogleCredentialStoreError::Authentication)
    }

    fn decode(bytes: &[u8]) -> Result<Self, GoogleCredentialStoreError> {
        let profile: StoredGoogleOAuthProfile = serde_json::from_slice(bytes)
            .map_err(|_| GoogleCredentialStoreError::Authentication)?;
        Ok(Self {
            configuration: profile.configuration.into_configuration()?,
            credential: profile.credential,
        })
    }
}

pub struct GoogleAuthorizationPersistence;

impl GoogleAuthorizationPersistence {
    /// Only explicit imports of the application's own desktop OAuth client
    /// are accepted. An existing account or different stored secret is never
    /// replaced. This preflight is read-only and can be repeated after login.
    pub fn can_import_same_client(
        configuration: &GoogleOAuthClientConfiguration,
        bundled: &GoogleOAuthClientConfiguration,
        secrets: &dyn SecretStoring,
    ) -> Result<(), GoogleCredentialStoreError> {
        if configuration.client_id() != bundled.client_id()
            || configuration
                .client_secret()
                .is_none_or(|value| value.trim().is_empty())
            || load_credential(secrets)?.is_some()
        {
            return Err(GoogleCredentialStoreError::Authentication);
        }
        if let Some(stored) = load_configuration(secrets)? {
            if stored != *configuration
                && !(stored.client_id() == configuration.client_id()
                    && stored.client_secret().is_none())
            {
                return Err(GoogleCredentialStoreError::Authentication);
            }
        }
        Ok(())
    }

    /// Called only after a successful authorization-code exchange and subject
    /// verification. Re-check the storage before writing; if credential
    /// storage fails, attempt to restore the previous configuration.
    pub fn save_imported_same_client(
        configuration: &GoogleOAuthClientConfiguration,
        bundled: &GoogleOAuthClientConfiguration,
        credential: &GoogleOAuthCredential,
        secrets: &dyn SecretStoring,
    ) -> Result<(), GoogleCredentialStoreError> {
        if !credential.validate_for(configuration) {
            return Err(GoogleCredentialStoreError::Authentication);
        }
        Self::can_import_same_client(configuration, bundled, secrets)?;
        let credential_bytes = encode_credential(credential)?;
        let configuration_bytes = serde_json::to_vec(
            &StoredOAuthClientConfiguration::from_configuration(configuration),
        )
        .map_err(|_| GoogleCredentialStoreError::Authentication)?;
        let previous = secrets.read(CONFIGURATION_ACCOUNT)?;
        let changed = load_configuration(secrets)?.as_ref() != Some(configuration);
        if changed {
            secrets.write(CONFIGURATION_ACCOUNT, Some(&configuration_bytes))?;
        }
        if let Err(error) = secrets.write(CREDENTIAL_ACCOUNT, Some(&credential_bytes)) {
            if changed {
                secrets.write(CONFIGURATION_ACCOUNT, previous.as_deref())?;
            }
            return Err(error);
        }
        Ok(())
    }

    /// Save a newly authorized account or reauthentication for an archived
    /// account. The active credential changes only when its immutable account
    /// identity still matches the profile being recovered.
    pub fn save(
        configuration: &GoogleOAuthClientConfiguration,
        credential: &GoogleOAuthCredential,
        recovering: Option<&GoogleOAuthProfile>,
        secrets: &dyn SecretStoring,
    ) -> Result<(), GoogleCredentialStoreError> {
        if !credential.validate_for(configuration) {
            return Err(GoogleCredentialStoreError::Authentication);
        }

        let current_configuration = read_configuration(secrets)?;
        let current_credential = read_credential(secrets)?;

        if let Some(recovering) = recovering {
            if configuration != &recovering.configuration
                || credential.client_id != recovering.credential.client_id
                || credential.subject != recovering.credential.subject
            {
                return Err(GoogleCredentialStoreError::Authentication);
            }

            let identity = account_namespace(&credential.client_id, &credential.subject);
            let updated_profile = GoogleOAuthProfile {
                configuration: configuration.clone(),
                credential: credential.clone(),
            };
            secrets.write(
                &format!("profile.{identity}"),
                Some(&updated_profile.encode()?),
            )?;

            let active_matches = current_configuration.as_ref() == Some(configuration)
                && current_credential.as_ref().is_some_and(|active| {
                    active.client_id == credential.client_id && active.subject == credential.subject
                });
            if active_matches {
                secrets.write(CREDENTIAL_ACCOUNT, Some(&encode_credential(credential)?))?;
            }
            return Ok(());
        }

        if current_configuration.as_ref() != Some(configuration) {
            return Err(GoogleCredentialStoreError::Authentication);
        }

        if let Some(current_credential) = current_credential {
            if current_credential.client_id != configuration.client_id() {
                return Err(GoogleCredentialStoreError::Authentication);
            }
            let identity =
                account_namespace(&current_credential.client_id, &current_credential.subject);
            let archived_profile = GoogleOAuthProfile {
                configuration: configuration.clone(),
                credential: current_credential,
            };
            secrets.write(
                &format!("profile.{identity}"),
                Some(&archived_profile.encode()?),
            )?;
        }

        secrets.write(CREDENTIAL_ACCOUNT, Some(&encode_credential(credential)?))
    }

    pub fn load_profile(
        secrets: &dyn SecretStoring,
        identity: &str,
    ) -> Result<Option<GoogleOAuthProfile>, GoogleCredentialStoreError> {
        if !is_valid_namespace(identity) {
            return Err(GoogleCredentialStoreError::Authentication);
        }
        let Some(bytes) = secrets.read(&format!("profile.{identity}"))? else {
            return Ok(None);
        };
        let profile = GoogleOAuthProfile::decode(&bytes)?;
        if !profile.credential.validate_for(&profile.configuration)
            || account_namespace(&profile.credential.client_id, &profile.credential.subject)
                != identity
        {
            return Err(GoogleCredentialStoreError::Authentication);
        }
        Ok(Some(profile))
    }
}

fn is_valid_namespace(identity: &str) -> bool {
    identity.len() == 64
        && identity
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Reuse an existing login in memory. An established Rust credential wins;
/// its errors do not silently fall back to another account. The caller
/// separately owns all future writes to the Rust service.
pub(crate) fn saved_rust_or_legacy_profile(
    owned: &dyn SecretStoring,
    legacy: &dyn SecretStoring,
    allow_borrow_legacy_login: bool,
) -> Result<Option<(GoogleOAuthProfile, bool)>, GoogleCredentialStoreError> {
    let own_configuration = load_configuration(owned)?;
    if let Some(credential) = load_credential(owned)? {
        let configuration = own_configuration.ok_or(GoogleCredentialStoreError::Authentication)?;
        if !credential.validate_for(&configuration) {
            return Err(GoogleCredentialStoreError::Authentication);
        }
        return Ok(Some((
            GoogleOAuthProfile {
                configuration,
                credential,
            },
            false,
        )));
    }
    if !allow_borrow_legacy_login {
        return Ok(None);
    }
    let Some(credential) = load_credential(legacy)? else {
        return Ok(None);
    };
    let configuration =
        load_configuration(legacy)?.ok_or(GoogleCredentialStoreError::Authentication)?;
    if !credential.validate_for(&configuration)
        || own_configuration
            .as_ref()
            .is_some_and(|owned| owned != &configuration)
    {
        return Err(GoogleCredentialStoreError::Authentication);
    }
    Ok(Some((
        GoogleOAuthProfile {
            configuration,
            credential,
        },
        true,
    )))
}

pub fn store_configuration(
    configuration: &GoogleOAuthClientConfiguration,
    secrets: &dyn SecretStoring,
) -> Result<(), GoogleCredentialStoreError> {
    let bytes = serde_json::to_vec(&StoredOAuthClientConfiguration::from_configuration(
        configuration,
    ))
    .map_err(|_| GoogleCredentialStoreError::Authentication)?;
    secrets.write(CONFIGURATION_ACCOUNT, Some(&bytes))
}

pub fn load_configuration(
    secrets: &dyn SecretStoring,
) -> Result<Option<GoogleOAuthClientConfiguration>, GoogleCredentialStoreError> {
    let Some(bytes) = secrets.read(CONFIGURATION_ACCOUNT)? else {
        return Ok(None);
    };
    let stored =
        serde_json::from_slice(&bytes).map_err(|_| GoogleCredentialStoreError::Authentication)?;
    StoredOAuthClientConfiguration::into_configuration(stored).map(Some)
}

pub fn load_credential(
    secrets: &dyn SecretStoring,
) -> Result<Option<GoogleOAuthCredential>, GoogleCredentialStoreError> {
    read_credential(secrets)
}

fn encode_credential(
    credential: &GoogleOAuthCredential,
) -> Result<Vec<u8>, GoogleCredentialStoreError> {
    serde_json::to_vec(credential).map_err(|_| GoogleCredentialStoreError::Authentication)
}

fn read_credential(
    secrets: &dyn SecretStoring,
) -> Result<Option<GoogleOAuthCredential>, GoogleCredentialStoreError> {
    secrets
        .read(CREDENTIAL_ACCOUNT)?
        .map(|bytes| {
            serde_json::from_slice(&bytes).map_err(|_| GoogleCredentialStoreError::Authentication)
        })
        .transpose()
}

fn read_configuration(
    secrets: &dyn SecretStoring,
) -> Result<Option<GoogleOAuthClientConfiguration>, GoogleCredentialStoreError> {
    load_configuration(secrets)
}

#[cfg(test)]
mod tests {
    use super::{
        CONFIGURATION_ACCOUNT, CREDENTIAL_ACCOUNT, DiagnosticsLogger, GOOGLE_KEYCHAIN_SERVICE,
        GenericPasswordKeychain, GoogleAuthorizationPersistence, GoogleCredentialStoreError,
        GoogleKeychainSecretStore, GoogleOAuthCredential, GoogleOAuthProfile, KeychainError,
        MemorySecretStore, SecretStoring, Stage, account_namespace, load_configuration,
        load_credential, store_configuration,
    };
    use crate::google_oauth::{GOOGLE_AUTH_URI, GOOGLE_TOKEN_URI, GoogleOAuthClientConfiguration};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    const CLIENT_ID: &str = "synthetic.apps.googleusercontent.com";

    fn configuration() -> GoogleOAuthClientConfiguration {
        GoogleOAuthClientConfiguration::bundled(CLIENT_ID).expect("synthetic client id is valid")
    }

    fn credential(subject: &str, refresh_token: &str) -> GoogleOAuthCredential {
        GoogleOAuthCredential::new(
            CLIENT_ID.to_owned(),
            subject.to_owned(),
            refresh_token.to_owned(),
        )
    }

    #[test]
    fn account_namespace_binds_client_id_and_subject_with_lowercase_sha256() {
        let expected = "59b271ae1bbcb1d31d41929817f4b16fb439eb4f31520b5ad1d5ce98920a7138";
        assert_eq!(account_namespace("a", "b"), expected);
        assert_eq!(account_namespace("a", "b").len(), 64);
        assert_ne!(account_namespace("a", "b"), account_namespace("a", "c"));
        assert_ne!(account_namespace("a\0b", ""), account_namespace("a", "b"));
    }

    #[test]
    fn saved_swift_login_is_borrowed_without_persistence() {
        let own = MemorySecretStore::default();
        let original = MemorySecretStore::default();
        let configuration = configuration();
        let borrowed = credential("legacy-fixture", "legacy-refresh-fixture");
        store_configuration(&configuration, &original).unwrap();
        original
            .write(
                CREDENTIAL_ACCOUNT,
                Some(&serde_json::to_vec(&borrowed).unwrap()),
            )
            .unwrap();
        let snapshots = [CONFIGURATION_ACCOUNT, CREDENTIAL_ACCOUNT]
            .map(|record| original.read(record).unwrap());

        let (profile, source_is_legacy) =
            super::saved_rust_or_legacy_profile(&own, &original, true)
                .unwrap()
                .unwrap();
        assert!(source_is_legacy);
        assert_eq!(profile.configuration, configuration);
        assert_eq!(profile.credential, borrowed);
        assert_eq!(own.read(CONFIGURATION_ACCOUNT).unwrap(), None);
        assert_eq!(own.read(CREDENTIAL_ACCOUNT).unwrap(), None);
        assert_eq!(
            snapshots,
            [CONFIGURATION_ACCOUNT, CREDENTIAL_ACCOUNT]
                .map(|record| original.read(record).unwrap())
        );
    }

    #[test]
    fn owned_login_wins_and_invalid_owned_login_does_not_fall_back() {
        let own = MemorySecretStore::default();
        let original = MemorySecretStore::default();
        let configuration = configuration();
        store_configuration(&configuration, &own).unwrap();
        store_configuration(&configuration, &original).unwrap();
        let own_credential = credential("own-fixture", "own-refresh-fixture");
        own.write(
            CREDENTIAL_ACCOUNT,
            Some(&serde_json::to_vec(&own_credential).unwrap()),
        )
        .unwrap();
        original
            .write(
                CREDENTIAL_ACCOUNT,
                Some(
                    &serde_json::to_vec(&credential("legacy-fixture", "legacy-refresh-fixture"))
                        .unwrap(),
                ),
            )
            .unwrap();

        let (profile, source_is_legacy) =
            super::saved_rust_or_legacy_profile(&own, &original, true)
                .unwrap()
                .unwrap();
        assert!(!source_is_legacy);
        assert_eq!(profile.credential, own_credential);

        own.write(CREDENTIAL_ACCOUNT, Some(b"malformed")).unwrap();
        assert_eq!(
            super::saved_rust_or_legacy_profile(&own, &original, true),
            Err(GoogleCredentialStoreError::Authentication)
        );
        assert_ne!(GOOGLE_KEYCHAIN_SERVICE, super::RUST_GOOGLE_KEYCHAIN_SERVICE);
    }

    #[test]
    fn signed_out_rust_session_never_reads_or_restores_swift_login() {
        struct NoLegacyAccess;
        impl SecretStoring for NoLegacyAccess {
            fn read(&self, _: &str) -> Result<Option<Vec<u8>>, GoogleCredentialStoreError> {
                panic!("opted-out startup must not access Swift Keychain");
            }
            fn write(&self, _: &str, _: Option<&[u8]>) -> Result<(), GoogleCredentialStoreError> {
                panic!("Swift Keychain is read-only");
            }
        }
        let own = MemorySecretStore::default();
        assert_eq!(
            super::saved_rust_or_legacy_profile(&own, &NoLegacyAccess, false).unwrap(),
            None
        );
    }

    #[test]
    fn legacy_swift_keychain_service_and_accounts_match() {
        // Identity/account names are the v0.2.1 storage contract, not assertions
        // against the old implementation (kept in tag v0.2.1).
        assert_eq!(
            GOOGLE_KEYCHAIN_SERVICE,
            "com.alexbeketov.gcalendar.google-rest"
        );
        assert_eq!(CONFIGURATION_ACCOUNT, "configuration");
        assert_eq!(CREDENTIAL_ACCOUNT, "credential");
    }

    #[test]
    fn keychain_adapter_uses_injected_fake_and_treats_missing_delete_as_success() {
        let keychain = FakeKeychain::default();
        let store = GoogleKeychainSecretStore::with_keychain(keychain);
        assert_eq!(
            GOOGLE_KEYCHAIN_SERVICE,
            "com.alexbeketov.gcalendar.google-rest"
        );
        assert_eq!(store.read("credential").unwrap(), None);
        store.write("credential", None).unwrap();
        store.write("credential", Some(b"synthetic-token")).unwrap();
        assert_eq!(
            store.read("credential").unwrap().unwrap(),
            b"synthetic-token"
        );
        store.write("credential", None).unwrap();
        store.write("credential", None).unwrap();
        assert_eq!(store.read("credential").unwrap(), None);
    }

    #[test]
    fn configuration_and_credentials_round_trip_swift_codable_keys_and_redact_secrets() {
        let secrets = MemorySecretStore::default();
        let configuration = configuration();
        store_configuration(&configuration, &secrets).unwrap();

        let config_json: serde_json::Value =
            serde_json::from_slice(&secrets.read(CONFIGURATION_ACCOUNT).unwrap().unwrap()).unwrap();
        assert_eq!(config_json["clientID"], CLIENT_ID);
        assert!(config_json.get("clientId").is_none());
        assert_eq!(
            load_configuration(&secrets).unwrap(),
            Some(configuration.clone())
        );

        let credential = credential("synthetic-subject", "synthetic-refresh-secret");
        secrets
            .write(
                CREDENTIAL_ACCOUNT,
                Some(&serde_json::to_vec(&credential).unwrap()),
            )
            .unwrap();
        let encoded = secrets.read(CREDENTIAL_ACCOUNT).unwrap().unwrap();
        let value: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(value["clientID"], CLIENT_ID);
        assert_eq!(value["refreshToken"], "synthetic-refresh-secret");
        assert!(value.get("grantedScopes").is_some());
        assert!(format!("{credential:?}").contains("[REDACTED]"));
        assert!(!format!("{credential:?}").contains("synthetic-refresh-secret"));
        assert!(!format!("{credential:?}").contains("synthetic-subject"));

        let profile = GoogleOAuthProfile {
            configuration: configuration.clone(),
            credential,
        };
        let display = format!("{profile:?}");
        assert!(display.contains("[REDACTED]"));
        assert!(!display.contains("synthetic-refresh-secret"));
        assert!(!display.contains("synthetic-subject"));
    }

    #[test]
    fn credential_decoder_defaults_scopes_for_legacy_swift_record() {
        let legacy = serde_json::json!({
            "clientID": CLIENT_ID,
            "subject": "synthetic-subject",
            "refreshToken": "synthetic-refresh"
        });
        let parsed: GoogleOAuthCredential = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed.granted_scopes.len(), 4);
        assert!(parsed.validate_for(&configuration()));
    }

    #[test]
    fn explicit_same_client_import_can_upgrade_legacy_configuration_only_after_authorization() {
        let secrets = MemorySecretStore::default();
        let bundled = configuration();
        store_configuration(&bundled, &secrets).unwrap();
        let imported = imported_configuration_for(CLIENT_ID, "synthetic-secret");
        let verified = credential("verified-subject", "verified-refresh");

        assert!(
            GoogleAuthorizationPersistence::can_import_same_client(&imported, &bundled, &secrets)
                .is_ok()
        );
        assert_eq!(load_configuration(&secrets).unwrap(), Some(bundled.clone()));
        assert_eq!(load_credential(&secrets).unwrap(), None);

        GoogleAuthorizationPersistence::save_imported_same_client(
            &imported, &bundled, &verified, &secrets,
        )
        .unwrap();
        assert_eq!(load_configuration(&secrets).unwrap(), Some(imported));
        assert_eq!(load_credential(&secrets).unwrap(), Some(verified));
    }

    fn imported_configuration_for(client_id: &str, secret: &str) -> GoogleOAuthClientConfiguration {
        GoogleOAuthClientConfiguration::imported(
            &serde_json::to_vec(&serde_json::json!({
                "installed": {
                    "client_id": client_id,
                    "client_secret": secret,
                    "auth_uri": GOOGLE_AUTH_URI,
                    "token_uri": GOOGLE_TOKEN_URI,
                    "redirect_uris": ["http://localhost"]
                }
            }))
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn explicit_import_rolls_back_configuration_when_credential_write_fails() {
        struct FailCredentialWrite(MemorySecretStore);
        impl SecretStoring for FailCredentialWrite {
            fn read(&self, account: &str) -> Result<Option<Vec<u8>>, GoogleCredentialStoreError> {
                self.0.read(account)
            }
            fn write(
                &self,
                account: &str,
                value: Option<&[u8]>,
            ) -> Result<(), GoogleCredentialStoreError> {
                if account == CREDENTIAL_ACCOUNT && value.is_some() {
                    return Err(GoogleCredentialStoreError::Unavailable);
                }
                self.0.write(account, value)
            }
        }
        let bundled = configuration();
        let imported = imported_configuration_for(CLIENT_ID, "synthetic-secret");
        let verified = credential("verified-subject", "verified-refresh");
        for has_previous in [false, true] {
            let secrets = FailCredentialWrite(MemorySecretStore::default());
            if has_previous {
                store_configuration(&bundled, &secrets).unwrap();
            }
            let previous = secrets.read(CONFIGURATION_ACCOUNT).unwrap();
            assert_eq!(
                GoogleAuthorizationPersistence::save_imported_same_client(
                    &imported, &bundled, &verified, &secrets
                ),
                Err(GoogleCredentialStoreError::Unavailable)
            );
            assert_eq!(secrets.read(CONFIGURATION_ACCOUNT).unwrap(), previous);
            assert_eq!(load_credential(&secrets).unwrap(), None);
        }
    }

    #[test]
    fn keychain_failure_diagnostics_are_only_fixed_stage_item_kind_and_numeric_status() {
        let path = std::env::temp_dir().join(format!(
            "g-calendar-keychain-log-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let logger = Arc::new(DiagnosticsLogger::new(&path, true).unwrap());
        let store = GoogleKeychainSecretStore::with_diagnostics(Some(Arc::clone(&logger)));
        let failure = KeychainError::Unavailable {
            stage: Stage::AddOrUpdate,
            status: -34018,
        };
        assert_eq!(
            store.report_failure("profile.SYNTHETIC-PRIVATE-IDENTIFIER", failure),
            GoogleCredentialStoreError::Unavailable
        );
        logger.flush().unwrap();
        let records = std::fs::read_dir(&path)
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect::<String>();
        let value: serde_json::Value = serde_json::from_str(records.trim()).unwrap();
        assert_eq!(value["event"], "keychainFailed");
        assert_eq!(value["keychainStage"], "addOrUpdate");
        assert_eq!(value["itemKind"], "archivedProfile");
        assert_eq!(value["osStatus"], -34018);
        assert!(value.as_object().unwrap().keys().all(|key| {
            [
                "time",
                "event",
                "outcome",
                "keychainStage",
                "itemKind",
                "osStatus",
            ]
            .contains(&key.as_str())
        }));
        assert!(!records.contains("SYNTHETIC-PRIVATE-IDENTIFIER"));
        drop(store);
        drop(logger);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn explicit_import_rejects_existing_credentials_other_clients_and_conflicting_secrets() {
        let secrets = MemorySecretStore::default();
        let bundled = configuration();
        store_configuration(&bundled, &secrets).unwrap();
        let imported = imported_configuration_for(CLIENT_ID, "synthetic-secret");
        let other_client =
            imported_configuration_for("other.apps.googleusercontent.com", "synthetic-secret");
        let empty_secret = imported_configuration_for(CLIENT_ID, "");
        let verified = credential("verified-subject", "verified-refresh");

        for invalid in [&other_client, &empty_secret] {
            assert!(
                GoogleAuthorizationPersistence::can_import_same_client(invalid, &bundled, &secrets)
                    .is_err()
            );
        }
        let existing = credential("old-subject", "old-refresh");
        GoogleAuthorizationPersistence::save(&bundled, &existing, None, &secrets).unwrap();
        assert!(
            GoogleAuthorizationPersistence::save_imported_same_client(
                &imported, &bundled, &verified, &secrets
            )
            .is_err()
        );
        assert_eq!(load_credential(&secrets).unwrap(), Some(existing));
        assert_eq!(load_configuration(&secrets).unwrap(), Some(bundled.clone()));
        secrets.write(CREDENTIAL_ACCOUNT, None).unwrap();
        let existing_configuration = imported_configuration_for(CLIENT_ID, "existing-secret");
        store_configuration(&existing_configuration, &secrets).unwrap();
        assert!(
            GoogleAuthorizationPersistence::save_imported_same_client(
                &imported, &bundled, &verified, &secrets
            )
            .is_err()
        );
        assert_eq!(
            load_configuration(&secrets).unwrap(),
            Some(existing_configuration)
        );
        assert_eq!(load_credential(&secrets).unwrap(), None);
    }

    #[test]
    fn new_account_archives_current_credential_before_replacement() {
        let secrets = MemorySecretStore::default();
        let configuration = configuration();
        store_configuration(&configuration, &secrets).unwrap();
        let previous = credential("previous-subject", "previous-refresh");
        secrets
            .write(
                CREDENTIAL_ACCOUNT,
                Some(&serde_json::to_vec(&previous).unwrap()),
            )
            .unwrap();

        let next = credential("next-subject", "next-refresh");
        GoogleAuthorizationPersistence::save(&configuration, &next, None, &secrets).unwrap();

        assert_eq!(load_credential(&secrets).unwrap(), Some(next));
        let old_identity = account_namespace(CLIENT_ID, "previous-subject");
        let archived = GoogleAuthorizationPersistence::load_profile(&secrets, &old_identity)
            .unwrap()
            .unwrap();
        assert_eq!(archived.credential, previous);
    }

    #[test]
    fn recovery_replaces_only_the_same_archived_account_and_keeps_journal_identity() {
        let secrets = MemorySecretStore::default();
        let configuration = configuration();
        store_configuration(&configuration, &secrets).unwrap();
        let old = credential("recovery-subject", "expired-refresh");
        let identity = account_namespace(CLIENT_ID, &old.subject);
        let old_profile = GoogleOAuthProfile {
            configuration: configuration.clone(),
            credential: old.clone(),
        };
        secrets
            .write(
                &format!("profile.{identity}"),
                Some(&old_profile.encode().unwrap()),
            )
            .unwrap();

        let other_active = credential("other-subject", "other-refresh");
        secrets
            .write(
                CREDENTIAL_ACCOUNT,
                Some(&serde_json::to_vec(&other_active).unwrap()),
            )
            .unwrap();
        let renewed = credential("recovery-subject", "renewed-refresh");
        GoogleAuthorizationPersistence::save(
            &configuration,
            &renewed,
            Some(&old_profile),
            &secrets,
        )
        .unwrap();

        assert_eq!(load_credential(&secrets).unwrap(), Some(other_active));
        let recovered = GoogleAuthorizationPersistence::load_profile(&secrets, &identity)
            .unwrap()
            .unwrap();
        assert_eq!(recovered.credential, renewed);
        assert_ne!(recovered.credential.refresh_token, old.refresh_token);
    }

    #[test]
    fn recovery_updates_active_credential_when_identity_still_matches() {
        let secrets = MemorySecretStore::default();
        let configuration = configuration();
        store_configuration(&configuration, &secrets).unwrap();
        let old = credential("active-subject", "expired-refresh");
        secrets
            .write(CREDENTIAL_ACCOUNT, Some(&serde_json::to_vec(&old).unwrap()))
            .unwrap();
        let profile = GoogleOAuthProfile {
            configuration: configuration.clone(),
            credential: old,
        };
        let renewed = credential("active-subject", "renewed-refresh");
        GoogleAuthorizationPersistence::save(&configuration, &renewed, Some(&profile), &secrets)
            .unwrap();
        assert_eq!(load_credential(&secrets).unwrap(), Some(renewed));
    }

    #[test]
    fn persistence_rejects_configuration_subject_and_scope_mismatches_before_writes() {
        let secrets = MemorySecretStore::default();
        let configuration = configuration();
        store_configuration(&configuration, &secrets).unwrap();
        let existing = credential("existing-subject", "existing-refresh");
        secrets
            .write(
                CREDENTIAL_ACCOUNT,
                Some(&serde_json::to_vec(&existing).unwrap()),
            )
            .unwrap();
        let previous_bytes = secrets.read(CREDENTIAL_ACCOUNT).unwrap().unwrap();

        let other_config =
            GoogleOAuthClientConfiguration::bundled("other.apps.googleusercontent.com").unwrap();
        let mismatched_config = GoogleOAuthCredential::new(
            "other.apps.googleusercontent.com".to_owned(),
            "new-subject".to_owned(),
            "new-refresh".to_owned(),
        );
        assert_eq!(
            GoogleAuthorizationPersistence::save(&other_config, &mismatched_config, None, &secrets),
            Err(GoogleCredentialStoreError::Authentication)
        );

        let recovering = GoogleOAuthProfile {
            configuration: configuration.clone(),
            credential: existing.clone(),
        };
        let wrong_subject = credential("wrong-subject", "wrong-refresh");
        assert_eq!(
            GoogleAuthorizationPersistence::save(
                &configuration,
                &wrong_subject,
                Some(&recovering),
                &secrets,
            ),
            Err(GoogleCredentialStoreError::Authentication)
        );

        let mut missing_scope = credential("new-subject", "new-refresh");
        missing_scope.granted_scopes.pop();
        assert_eq!(
            GoogleAuthorizationPersistence::save(&configuration, &missing_scope, None, &secrets),
            Err(GoogleCredentialStoreError::Authentication)
        );
        assert_eq!(
            secrets.read(CREDENTIAL_ACCOUNT).unwrap().unwrap(),
            previous_bytes
        );
    }

    #[derive(Default)]
    struct FakeKeychain {
        items: Mutex<HashMap<(String, String), Vec<u8>>>,
    }

    impl GenericPasswordKeychain for FakeKeychain {
        fn read(&self, service: &str, account: &str) -> Result<Vec<u8>, KeychainError> {
            self.items
                .lock()
                .unwrap()
                .get(&(service.to_owned(), account.to_owned()))
                .cloned()
                .ok_or(KeychainError::NotFound)
        }

        fn write(&self, service: &str, account: &str, value: &[u8]) -> Result<(), KeychainError> {
            self.items
                .lock()
                .unwrap()
                .insert((service.to_owned(), account.to_owned()), value.to_vec());
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            self.items
                .lock()
                .unwrap()
                .remove(&(service.to_owned(), account.to_owned()))
                .map(|_| ())
                .ok_or(KeychainError::NotFound)
        }
    }

    #[test]
    fn stored_configuration_preserves_the_swift_endpoint_contract() {
        let stored = serde_json::json!({
            "clientID": CLIENT_ID,
            "clientSecret": "synthetic-client-secret"
        });
        let bytes = serde_json::to_vec(&serde_json::json!({
            "installed": {
                "client_id": stored["clientID"],
                "client_secret": stored["clientSecret"],
                "auth_uri": GOOGLE_AUTH_URI,
                "token_uri": GOOGLE_TOKEN_URI,
                "redirect_uris": ["http://localhost"]
            }
        }))
        .unwrap();
        let decoded = GoogleOAuthClientConfiguration::imported(&bytes).unwrap();
        assert_eq!(decoded.client_id(), CLIENT_ID);
        assert_eq!(decoded.client_secret(), Some("synthetic-client-secret"));
        assert_eq!(GOOGLE_TOKEN_URI, "https://oauth2.googleapis.com/token");

        let secrets = MemorySecretStore::default();
        store_configuration(&decoded, &secrets).unwrap();
        let stored_again: serde_json::Value =
            serde_json::from_slice(&secrets.read(CONFIGURATION_ACCOUNT).unwrap().unwrap()).unwrap();
        assert_eq!(stored_again["clientID"], CLIENT_ID);
        assert_eq!(stored_again["clientSecret"], "synthetic-client-secret");
        assert_eq!(load_configuration(&secrets).unwrap(), Some(decoded));
    }
}
