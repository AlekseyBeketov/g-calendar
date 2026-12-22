//! Account-scoped Google credentials and macOS Keychain storage.
//!
//! The Rust-owned service is separate; a read-only adapter can borrow the
//! legacy Swift credential without copying or changing it.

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
    Unavailable,
}

#[derive(Default)]
struct SystemGenericPasswordKeychain;

impl GenericPasswordKeychain for SystemGenericPasswordKeychain {
    fn read(&self, service: &str, account: &str) -> Result<Vec<u8>, KeychainError> {
        use security_framework::passwords::{PasswordOptions, generic_password};

        generic_password(PasswordOptions::new_generic_password(service, account)).map_err(|error| {
            if error.code() == ERR_SEC_ITEM_NOT_FOUND {
                KeychainError::NotFound
            } else {
                KeychainError::Unavailable
            }
        })
    }

    fn write(&self, service: &str, account: &str, value: &[u8]) -> Result<(), KeychainError> {
        use security_framework::access_control::{ProtectionMode, SecAccessControl};
        use security_framework::passwords::{
            AccessControlOptions, PasswordOptions, generic_password, set_generic_password,
            set_generic_password_options,
        };

        // Updating an existing Swift-created item through the simpler API
        // retains its existing access attributes. New items receive the same
        // after-first-unlock, device-only protection as the Swift store.
        match generic_password(PasswordOptions::new_generic_password(service, account)) {
            Ok(_) => {
                return set_generic_password(service, account, value)
                    .map_err(|_| KeychainError::Unavailable);
            }
            Err(error) if error.code() == ERR_SEC_ITEM_NOT_FOUND => {}
            Err(_) => return Err(KeychainError::Unavailable),
        }

        let access_control = SecAccessControl::create_with_protection(
            Some(ProtectionMode::AccessibleAfterFirstUnlockThisDeviceOnly),
            AccessControlOptions::empty().bits(),
        )
        .map_err(|_| KeychainError::Unavailable)?;
        let mut options = PasswordOptions::new_generic_password(service, account);
        options.set_access_control(access_control);
        set_generic_password_options(value, options).map_err(|error| {
            if error.code() == ERR_SEC_ITEM_NOT_FOUND {
                KeychainError::NotFound
            } else {
                KeychainError::Unavailable
            }
        })
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        use security_framework::passwords::delete_generic_password;

        delete_generic_password(service, account).map_err(|error| {
            if error.code() == ERR_SEC_ITEM_NOT_FOUND {
                KeychainError::NotFound
            } else {
                KeychainError::Unavailable
            }
        })
    }
}

/// Writable Rust Keychain adapter: no key in the Swift service can be changed.
pub struct GoogleKeychainSecretStore {
    keychain: Arc<dyn GenericPasswordKeychain>,
}

impl Default for GoogleKeychainSecretStore {
    fn default() -> Self {
        Self {
            keychain: Arc::new(SystemGenericPasswordKeychain),
        }
    }
}

impl GoogleKeychainSecretStore {
    #[cfg(test)]
    fn with_keychain(keychain: impl GenericPasswordKeychain + 'static) -> Self {
        Self {
            keychain: Arc::new(keychain),
        }
    }
}

impl SecretStoring for GoogleKeychainSecretStore {
    fn read(&self, account: &str) -> Result<Option<Vec<u8>>, GoogleCredentialStoreError> {
        match self.keychain.read(RUST_GOOGLE_KEYCHAIN_SERVICE, account) {
            Ok(value) => Ok(Some(value)),
            Err(KeychainError::NotFound) => Ok(None),
            Err(KeychainError::Unavailable) => Err(GoogleCredentialStoreError::Unavailable),
        }
    }

    fn write(&self, account: &str, value: Option<&[u8]>) -> Result<(), GoogleCredentialStoreError> {
        match value {
            Some(value) => self
                .keychain
                .write(RUST_GOOGLE_KEYCHAIN_SERVICE, account, value)
                .map_err(|_| GoogleCredentialStoreError::Unavailable),
            None => match self.keychain.delete(RUST_GOOGLE_KEYCHAIN_SERVICE, account) {
                Ok(()) | Err(KeychainError::NotFound) => Ok(()),
                Err(KeychainError::Unavailable) => Err(GoogleCredentialStoreError::Unavailable),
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
        CONFIGURATION_ACCOUNT, CREDENTIAL_ACCOUNT, GOOGLE_KEYCHAIN_SERVICE,
        GenericPasswordKeychain, GoogleAuthorizationPersistence, GoogleCredentialStoreError,
        GoogleKeychainSecretStore, GoogleOAuthCredential, GoogleOAuthProfile, KeychainError,
        MemorySecretStore, SecretStoring, account_namespace, load_configuration, load_credential,
        store_configuration,
    };
    use crate::google_oauth::{GOOGLE_AUTH_URI, GOOGLE_TOKEN_URI, GoogleOAuthClientConfiguration};
    use std::collections::HashMap;
    use std::sync::Mutex;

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
