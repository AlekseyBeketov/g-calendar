//! Google Desktop OAuth primitives and loopback callback validation.
//!
//! This module does not perform token exchange, persist credentials, or open a
//! browser. Those operations belong to the transport and macOS integration
//! boundaries.

use crate::diagnostics::{
    OAuthDiagnosticFailure, OAuthDiagnosticReason as Reason, OAuthDiagnosticStage as Stage,
};
use crate::google_credentials::GoogleOAuthCredential;
use crate::google_request::HttpMethod;
use crate::google_runner::{
    GoogleAccessTokenProvider, GoogleHttpClient, GoogleHttpRequest, GoogleHttpResponse,
    HttpFailure, TokenFailure,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::digest::{SHA256, digest};
use security_framework::random::SecRandom;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use url::Url;

pub const GOOGLE_AUTHORIZATION_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_AUTH_URI: &str = "https://accounts.google.com/o/oauth2/auth";
pub const GOOGLE_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
pub const GOOGLE_CALENDAR_MANAGEMENT_SCOPE: &str =
    "https://www.googleapis.com/auth/calendar.calendars";
pub const GOOGLE_PROFILE_SCOPE: &str = "profile";
pub const GOOGLE_USERINFO_PROFILE_SCOPE: &str = "https://www.googleapis.com/auth/userinfo.profile";
pub const OAUTH_CALLBACK_PATH: &str = "/oauth/callback";

const MAX_IMPORTED_CONFIGURATION_BYTES: usize = 65_536;
pub(crate) const MAX_CALLBACK_BYTES: usize = 8192;
const MAX_OAUTH_RESPONSE_BYTES: usize = 65_536;
const TOKEN_EXPIRY_SAFETY_MARGIN: Duration = Duration::from_secs(60);

const GOOGLE_SCOPES: [&str; 4] = [
    "https://www.googleapis.com/auth/tasks",
    "https://www.googleapis.com/auth/calendar.events",
    "https://www.googleapis.com/auth/calendar.calendarlist.readonly",
    "openid",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoogleOAuthError {
    InvalidConfiguration,
    Authentication,
}

impl fmt::Display for GoogleOAuthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfiguration => {
                formatter.write_str("Google OAuth client configuration is invalid")
            }
            Self::Authentication => formatter.write_str("Google authentication failed"),
        }
    }
}

impl std::error::Error for GoogleOAuthError {}

#[derive(Clone, PartialEq, Eq)]
pub struct GoogleOAuthClientConfiguration {
    client_id: String,
    client_secret: Option<String>,
}

impl fmt::Debug for GoogleOAuthClientConfiguration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleOAuthClientConfiguration")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl GoogleOAuthClientConfiguration {
    pub fn bundled(client_id: &str) -> Option<Self> {
        is_valid_client_id(client_id).then(|| Self {
            client_id: client_id.to_owned(),
            client_secret: None,
        })
    }

    /// Explicit local import only. Do not search for credentials or expose
    /// file contents/path in an error. Read at most the existing parser limit.
    pub fn imported_from_file(path: &std::path::Path) -> Result<Self, GoogleOAuthError> {
        use std::io::Read;
        let file = std::fs::File::open(path).map_err(|_| GoogleOAuthError::InvalidConfiguration)?;
        let metadata = file
            .metadata()
            .map_err(|_| GoogleOAuthError::InvalidConfiguration)?;
        if !metadata.is_file() || metadata.len() > MAX_IMPORTED_CONFIGURATION_BYTES as u64 {
            return Err(GoogleOAuthError::InvalidConfiguration);
        }
        let mut data = Vec::new();
        file.take(MAX_IMPORTED_CONFIGURATION_BYTES as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|_| GoogleOAuthError::InvalidConfiguration)?;
        Self::imported(&data)
    }

    pub fn imported(data: &[u8]) -> Result<Self, GoogleOAuthError> {
        if data.len() > MAX_IMPORTED_CONFIGURATION_BYTES {
            return Err(GoogleOAuthError::InvalidConfiguration);
        }
        let value: serde_json::Value =
            serde_json::from_slice(data).map_err(|_| GoogleOAuthError::InvalidConfiguration)?;
        let root = value
            .as_object()
            .ok_or(GoogleOAuthError::InvalidConfiguration)?;
        if root.contains_key("web") {
            return Err(GoogleOAuthError::InvalidConfiguration);
        }
        let installed = root
            .get("installed")
            .and_then(serde_json::Value::as_object)
            .ok_or(GoogleOAuthError::InvalidConfiguration)?;

        let client_id = installed
            .get("client_id")
            .and_then(serde_json::Value::as_str)
            .filter(|value| is_valid_client_id(value))
            .ok_or(GoogleOAuthError::InvalidConfiguration)?;
        if installed
            .get("auth_uri")
            .and_then(serde_json::Value::as_str)
            != Some(GOOGLE_AUTH_URI)
            || installed
                .get("token_uri")
                .and_then(serde_json::Value::as_str)
                != Some(GOOGLE_TOKEN_URI)
        {
            return Err(GoogleOAuthError::InvalidConfiguration);
        }

        let redirects = installed
            .get("redirect_uris")
            .and_then(serde_json::Value::as_array)
            .filter(|values| values.iter().all(serde_json::Value::is_string))
            .ok_or(GoogleOAuthError::InvalidConfiguration)?;
        if !redirects
            .iter()
            .filter_map(serde_json::Value::as_str)
            .any(|redirect| matches!(redirect, "http://localhost" | "http://127.0.0.1"))
        {
            return Err(GoogleOAuthError::InvalidConfiguration);
        }

        Ok(Self {
            client_id: client_id.to_owned(),
            client_secret: installed
                .get("client_secret")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
        })
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub fn client_secret(&self) -> Option<&str> {
        self.client_secret.as_deref()
    }
}

fn is_valid_client_id(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= 1024
        && value.ends_with(".apps.googleusercontent.com")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GooglePkce {
    verifier: String,
    state: String,
}

impl GooglePkce {
    pub fn create() -> Result<Self, GoogleOAuthError> {
        fn random_urlsafe() -> Result<String, GoogleOAuthError> {
            let mut bytes = [0; 32];
            SecRandom::default()
                .copy_bytes(&mut bytes)
                .map_err(|_| GoogleOAuthError::Authentication)?;
            Ok(URL_SAFE_NO_PAD.encode(bytes))
        }

        Ok(Self {
            verifier: random_urlsafe()?,
            state: random_urlsafe()?,
        })
    }

    pub fn verifier(&self) -> &str {
        &self.verifier
    }

    pub fn state(&self) -> &str {
        &self.state
    }

    pub fn challenge(&self) -> String {
        URL_SAFE_NO_PAD.encode(digest(&SHA256, self.verifier.as_bytes()).as_ref())
    }
}

pub struct GoogleOAuthEndpoint;

impl GoogleOAuthEndpoint {
    pub fn scopes() -> &'static [&'static str] {
        &GOOGLE_SCOPES
    }

    pub fn requested_scopes() -> Vec<&'static str> {
        GOOGLE_SCOPES
            .into_iter()
            .chain([GOOGLE_CALENDAR_MANAGEMENT_SCOPE, GOOGLE_PROFILE_SCOPE])
            .collect()
    }

    pub fn has_profile_scope(granted: &[String]) -> bool {
        granted
            .iter()
            .any(|scope| scope == GOOGLE_PROFILE_SCOPE || scope == GOOGLE_USERINFO_PROFILE_SCOPE)
    }

    pub fn loopback_redirect_url(port: u16) -> Result<Url, GoogleOAuthError> {
        if port == 0 {
            return Err(GoogleOAuthError::InvalidConfiguration);
        }
        let url = Url::parse(&format!("http://127.0.0.1:{port}{OAUTH_CALLBACK_PATH}"))
            .map_err(|_| GoogleOAuthError::InvalidConfiguration)?;
        validate_loopback_redirect(&url)?;
        Ok(url)
    }

    pub fn authorization_url(
        configuration: &GoogleOAuthClientConfiguration,
        pkce: &GooglePkce,
        redirect: &Url,
    ) -> Result<Url, GoogleOAuthError> {
        validate_loopback_redirect(redirect)?;
        let scopes = Self::requested_scopes().join(" ");
        let values = BTreeMap::from([
            ("access_type", "offline".to_owned()),
            ("client_id", configuration.client_id.clone()),
            ("code_challenge", pkce.challenge()),
            ("code_challenge_method", "S256".to_owned()),
            ("prompt", "consent".to_owned()),
            ("redirect_uri", redirect.as_str().to_owned()),
            ("response_type", "code".to_owned()),
            ("scope", scopes),
            ("state", pkce.state.clone()),
        ]);
        let query = encode_form_pairs(&values);
        Url::parse(&format!("{GOOGLE_AUTHORIZATION_ENDPOINT}?{query}"))
            .map_err(|_| GoogleOAuthError::InvalidConfiguration)
    }

    pub fn form(values: &BTreeMap<String, String>) -> Vec<u8> {
        encode_form_pairs(values).into_bytes()
    }

    /// Exchanges the validated loopback authorization code and binds it to
    /// the Google subject returned by the same access token.
    pub fn exchange_authorization_code(
        http: &dyn GoogleHttpClient,
        configuration: &GoogleOAuthClientConfiguration,
        code: &str,
        pkce: &GooglePkce,
        redirect: &Url,
        deadline: Instant,
    ) -> Result<GoogleOAuthCredential, TokenFailure> {
        if code.is_empty() || code.len() > MAX_CALLBACK_BYTES {
            return Err(TokenFailure::Authentication);
        }
        validate_loopback_redirect(redirect).map_err(|_| TokenFailure::Authentication)?;

        let mut values = BTreeMap::from([
            ("client_id".to_owned(), configuration.client_id.clone()),
            ("code".to_owned(), code.to_owned()),
            ("code_verifier".to_owned(), pkce.verifier.clone()),
            ("grant_type".to_owned(), "authorization_code".to_owned()),
            ("redirect_uri".to_owned(), redirect.as_str().to_owned()),
        ]);
        if let Some(secret) = configuration.client_secret.as_ref() {
            values.insert("client_secret".to_owned(), secret.clone());
        }

        let token = request_token(http, &values, deadline, true, true)?;
        let subject = Self::user_info(http, &token.access_token, deadline)?.subject;
        let refresh_token = token.refresh_token.ok_or(TokenFailure::Authentication)?;
        let granted_scopes = token.scopes.ok_or(TokenFailure::Authentication)?;
        let mut credential =
            GoogleOAuthCredential::new(configuration.client_id.clone(), subject, refresh_token);
        credential.granted_scopes = granted_scopes;
        Ok(credential)
    }

    /// Reads the trusted OpenID subject and optional display claims. The
    /// caller must compare the subject with the profile that owns the token.
    pub fn user_info(
        http: &dyn GoogleHttpClient,
        access_token: &str,
        deadline: Instant,
    ) -> Result<GoogleOAuthUserInfo, TokenFailure> {
        if access_token.is_empty() {
            return Err(oauth_authentication_failure(
                http,
                Stage::UserInfo,
                None,
                Reason::MissingAccessToken,
            ));
        }
        let timeout = oauth_timeout(http, Stage::UserInfo, deadline)?;
        let request = GoogleHttpRequest {
            operation: None,
            method: HttpMethod::Get,
            url: "https://openidconnect.googleapis.com/v1/userinfo".to_owned(),
            headers: BTreeMap::from([(
                "authorization".to_owned(),
                format!("Bearer {access_token}"),
            )]),
            body: None,
            timeout,
        };
        let response = send_oauth_request(http, Stage::UserInfo, &request, deadline)?;
        let invalid = || {
            oauth_authentication_failure(http, Stage::UserInfo, Some(200), Reason::InvalidResponse)
        };
        let value: Value = serde_json::from_slice(&response.body).map_err(|_| invalid())?;
        let object = value.as_object().ok_or_else(invalid)?;
        let subject = object
            .get("sub")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= 255)
            .ok_or_else(invalid)?;

        Ok(GoogleOAuthUserInfo {
            subject: subject.to_owned(),
            name: object
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned),
            picture: object
                .get("picture")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }

    pub fn callback_code(
        request: &str,
        port: u16,
        expected_state: &str,
    ) -> Result<String, GoogleOAuthError> {
        if request.len() > MAX_CALLBACK_BYTES || port == 0 || expected_state.is_empty() {
            return Err(GoogleOAuthError::Authentication);
        }
        let (headers, body) = request
            .split_once("\r\n\r\n")
            .ok_or(GoogleOAuthError::Authentication)?;
        if !body.is_empty() {
            return Err(GoogleOAuthError::Authentication);
        }

        let mut lines = headers.split("\r\n");
        let request_line = lines.next().ok_or(GoogleOAuthError::Authentication)?;
        let parts: Vec<_> = request_line
            .split(' ')
            .filter(|part| !part.is_empty())
            .collect();
        if parts.len() != 3 || parts[0] != "GET" || parts[2] != "HTTP/1.1" {
            return Err(GoogleOAuthError::Authentication);
        }
        let target = parts[1];
        if !target.starts_with("/oauth/callback?") {
            return Err(GoogleOAuthError::Authentication);
        }

        let host_headers: Vec<_> = lines
            .filter(|line| line.to_ascii_lowercase().starts_with("host:"))
            .collect();
        if host_headers.len() != 1
            || host_headers[0].get(5..).map(str::trim) != Some(format!("127.0.0.1:{port}").as_str())
        {
            return Err(GoogleOAuthError::Authentication);
        }

        let callback = Url::parse(&format!("http://127.0.0.1:{port}{target}"))
            .map_err(|_| GoogleOAuthError::Authentication)?;
        if callback.scheme() != "http"
            || callback.host_str() != Some("127.0.0.1")
            || callback.port_or_known_default() != Some(port)
            || callback.path() != OAUTH_CALLBACK_PATH
            || callback.username() != ""
            || callback.password().is_some()
            || callback.fragment().is_some()
        {
            return Err(GoogleOAuthError::Authentication);
        }

        let mut names = HashSet::new();
        let mut code = None;
        let mut state = None;
        let mut has_error = false;
        for (name, value) in callback.query_pairs() {
            if !names.insert(name.to_string()) {
                return Err(GoogleOAuthError::Authentication);
            }
            match name.as_ref() {
                "code" => code = Some(value.into_owned()),
                "state" => state = Some(value.into_owned()),
                "error" => has_error = true,
                _ => {}
            }
        }
        if has_error || state.as_deref() != Some(expected_state) {
            return Err(GoogleOAuthError::Authentication);
        }
        code.filter(|value| !value.is_empty())
            .ok_or(GoogleOAuthError::Authentication)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct GoogleOAuthUserInfo {
    pub subject: String,
    pub name: Option<String>,
    pub picture: Option<String>,
}

impl fmt::Debug for GoogleOAuthUserInfo {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleOAuthUserInfo")
            .field("subject", &"[REDACTED]")
            .field("has_name", &self.name.is_some())
            .field("has_picture", &self.picture.is_some())
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct GoogleOAuthToken {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Duration,
    scopes: Option<Vec<String>>,
}

impl fmt::Debug for GoogleOAuthToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleOAuthToken")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_in", &self.expires_in)
            .field("scopes", &self.scopes)
            .finish()
    }
}

fn request_token(
    http: &dyn GoogleHttpClient,
    values: &BTreeMap<String, String>,
    deadline: Instant,
    require_scope: bool,
    require_refresh_token: bool,
) -> Result<GoogleOAuthToken, TokenFailure> {
    let timeout = oauth_timeout(http, Stage::Token, deadline)?;
    let request = GoogleHttpRequest {
        operation: None,
        method: HttpMethod::Post,
        url: GOOGLE_TOKEN_URI.to_owned(),
        headers: BTreeMap::from([(
            "content-type".to_owned(),
            "application/x-www-form-urlencoded".to_owned(),
        )]),
        body: Some(GoogleOAuthEndpoint::form(values)),
        timeout,
    };
    let response = send_oauth_request(http, Stage::Token, &request, deadline)?;
    let invalid =
        || oauth_authentication_failure(http, Stage::Token, Some(200), Reason::InvalidResponse);
    let value: Value = serde_json::from_slice(&response.body).map_err(|_| invalid())?;
    let object = value.as_object().ok_or_else(invalid)?;
    if object.get("token_type").and_then(Value::as_str) != Some("Bearer") {
        return Err(invalid());
    }
    let access_token = object
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            oauth_authentication_failure(http, Stage::Token, Some(200), Reason::MissingAccessToken)
        })?
        .to_owned();
    let expires_in = object
        .get("expires_in")
        .and_then(Value::as_f64)
        .filter(|seconds| seconds.is_finite() && *seconds > 60.0 && *seconds <= 86_400.0)
        .ok_or_else(invalid)?;

    let scopes = object.get("scope").and_then(Value::as_str).map(|scopes| {
        scopes
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    });
    if require_scope && scopes.is_none() {
        return Err(invalid());
    }
    if let Some(scopes) = &scopes
        && !GOOGLE_SCOPES
            .iter()
            .all(|required| scopes.iter().any(|granted| granted == required))
    {
        return Err(invalid());
    }

    let refresh_token = object
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_owned);
    if require_refresh_token && refresh_token.is_none() {
        return Err(oauth_authentication_failure(
            http,
            Stage::Token,
            Some(200),
            Reason::MissingRefreshToken,
        ));
    }

    Ok(GoogleOAuthToken {
        access_token,
        refresh_token,
        expires_in: Duration::from_secs_f64(expires_in),
        scopes,
    })
}

fn record_oauth_failure(
    http: &dyn GoogleHttpClient,
    stage: Stage,
    status: Option<u16>,
    reason: Reason,
) {
    http.record_oauth_failure(OAuthDiagnosticFailure {
        stage,
        status,
        reason,
    });
}

fn oauth_authentication_failure(
    http: &dyn GoogleHttpClient,
    stage: Stage,
    status: Option<u16>,
    reason: Reason,
) -> TokenFailure {
    record_oauth_failure(http, stage, status, reason);
    TokenFailure::Authentication
}

fn oauth_timeout(
    http: &dyn GoogleHttpClient,
    stage: Stage,
    deadline: Instant,
) -> Result<Duration, TokenFailure> {
    remaining_timeout(deadline)
        .inspect_err(|_| record_oauth_failure(http, stage, None, Reason::Timeout))
}

fn oauth_http_reason(body: &[u8]) -> Reason {
    // Match only the documented, fixed codes. Never copy provider strings,
    // error descriptions, account identifiers or token data to diagnostics.
    if body.len() > MAX_OAUTH_RESPONSE_BYTES {
        return Reason::ResponseTooLarge;
    }
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Reason::HttpError;
    };
    match value.get("error").and_then(Value::as_str) {
        Some("invalid_grant") => Reason::InvalidGrant,
        Some("invalid_client") => Reason::InvalidClient,
        Some("invalid_request") => Reason::InvalidRequest,
        Some("invalid_token") => Reason::InvalidToken,
        Some("unauthorized_client") => Reason::UnauthorizedClient,
        Some("temporarily_unavailable") => Reason::TemporarilyUnavailable,
        Some("server_error") => Reason::ServerError,
        _ => Reason::HttpError,
    }
}

fn send_oauth_request(
    http: &dyn GoogleHttpClient,
    stage: Stage,
    request: &GoogleHttpRequest,
    deadline: Instant,
) -> Result<GoogleHttpResponse, TokenFailure> {
    let response = http
        .send(request, MAX_OAUTH_RESPONSE_BYTES, None)
        .map_err(|error| {
            let reason = match error {
                HttpFailure::Network => Reason::Network,
                HttpFailure::Redirected => Reason::Redirected,
                HttpFailure::TimedOut => Reason::Timeout,
                HttpFailure::OutputTooLarge => Reason::ResponseTooLarge,
                HttpFailure::Cancelled => Reason::Cancelled,
            };
            record_oauth_failure(http, stage, None, reason);
            map_http_failure(error)
        })?;
    let reason = if remaining_timeout(deadline).is_err() {
        Some(Reason::Timeout)
    } else if response.status_code != 200 {
        Some(oauth_http_reason(&response.body))
    } else if response.body.len() > MAX_OAUTH_RESPONSE_BYTES {
        Some(Reason::ResponseTooLarge)
    } else {
        None
    };
    if let Some(reason) = reason {
        return Err(oauth_authentication_failure(
            http,
            stage,
            Some(response.status_code),
            reason,
        ));
    }
    Ok(response)
}

fn remaining_timeout(deadline: Instant) -> Result<Duration, TokenFailure> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(TokenFailure::TimedOut)
}

fn map_http_failure(error: HttpFailure) -> TokenFailure {
    match error {
        HttpFailure::TimedOut => TokenFailure::TimedOut,
        HttpFailure::Cancelled => TokenFailure::Cancelled,
        HttpFailure::Network | HttpFailure::Redirected | HttpFailure::OutputTooLarge => {
            TokenFailure::Authentication
        }
    }
}

struct CachedAccessToken {
    value: String,
    expires_at: Instant,
    avatar: Option<crate::google_account_avatar::VerifiedAvatarUrl>,
}

#[derive(Default)]
struct AccessTokenState {
    cached: Option<CachedAccessToken>,
    refreshing: bool,
    generation: u64,
    last_failure: Option<TokenFailure>,
}

/// Refreshes and caches one Google access token bound to the credential's
/// immutable subject. One in-flight refresh serves concurrent readers.
pub struct GoogleOAuthAccessTokenProvider {
    configuration: GoogleOAuthClientConfiguration,
    credential: GoogleOAuthCredential,
    http: Arc<dyn GoogleHttpClient>,
    state: Mutex<AccessTokenState>,
    changed: Condvar,
}

impl fmt::Debug for GoogleOAuthAccessTokenProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleOAuthAccessTokenProvider")
            .field("account_bound", &true)
            .field(
                "cached",
                &self
                    .state
                    .lock()
                    .map(|state| state.cached.is_some())
                    .unwrap_or(false),
            )
            .finish()
    }
}

impl GoogleOAuthAccessTokenProvider {
    pub fn new(
        configuration: GoogleOAuthClientConfiguration,
        credential: GoogleOAuthCredential,
        http: Arc<dyn GoogleHttpClient>,
    ) -> Self {
        Self {
            configuration,
            credential,
            http,
            state: Mutex::new(AccessTokenState::default()),
            changed: Condvar::new(),
        }
    }

    pub(crate) fn verified_avatar_url(
        &self,
    ) -> Option<crate::google_account_avatar::VerifiedAvatarUrl> {
        self.state.try_lock().ok()?.cached.as_ref()?.avatar.clone()
    }

    fn refresh(&self, deadline: Instant) -> Result<CachedAccessToken, TokenFailure> {
        if !self.credential.validate_for(&self.configuration) {
            return Err(TokenFailure::Authentication);
        }
        let mut values = BTreeMap::from([
            ("client_id".to_owned(), self.configuration.client_id.clone()),
            ("grant_type".to_owned(), "refresh_token".to_owned()),
            (
                "refresh_token".to_owned(),
                self.credential.refresh_token.clone(),
            ),
        ]);
        if let Some(secret) = self.configuration.client_secret.as_ref() {
            values.insert("client_secret".to_owned(), secret.clone());
        }
        let token = request_token(&*self.http, &values, deadline, false, false)?;
        let user_info = GoogleOAuthEndpoint::user_info(&*self.http, &token.access_token, deadline)?;
        if user_info.subject != self.credential.subject {
            return Err(oauth_authentication_failure(
                &*self.http,
                Stage::UserInfo,
                Some(200),
                Reason::SubjectMismatch,
            ));
        }
        let avatar = if GoogleOAuthEndpoint::has_profile_scope(&self.credential.granted_scopes)
            && token
                .scopes
                .as_ref()
                .is_none_or(|scopes| GoogleOAuthEndpoint::has_profile_scope(scopes))
        {
            user_info
                .picture
                .as_deref()
                .and_then(crate::google_account_avatar::VerifiedAvatarUrl::parse)
        } else {
            None
        };
        let expires_at = Instant::now()
            .checked_add(token.expires_in)
            .ok_or(TokenFailure::TimedOut)?;
        Ok(CachedAccessToken {
            value: token.access_token,
            expires_at,
            avatar,
        })
    }
}

impl GoogleAccessTokenProvider for GoogleOAuthAccessTokenProvider {
    fn access_token(&self, force_refresh: bool, deadline: Instant) -> Result<String, TokenFailure> {
        if !self.credential.validate_for(&self.configuration) {
            return Err(oauth_authentication_failure(
                &*self.http,
                Stage::Token,
                None,
                Reason::InvalidCredential,
            ));
        }

        let mut state = self
            .state
            .lock()
            .map_err(|_| TokenFailure::Authentication)?;
        let observed_generation = state.generation;
        while state.refreshing {
            let timeout = remaining_timeout(deadline)?;
            let (next_state, wait) = self
                .changed
                .wait_timeout(state, timeout)
                .map_err(|_| TokenFailure::Authentication)?;
            state = next_state;
            if wait.timed_out() && state.refreshing {
                return Err(TokenFailure::TimedOut);
            }
        }

        if state.generation != observed_generation {
            if let Some(error) = state.last_failure {
                return Err(error);
            }
            if let Some(token) = state.cached.as_ref().filter(|token| {
                token.expires_at.saturating_duration_since(Instant::now())
                    > TOKEN_EXPIRY_SAFETY_MARGIN
            }) {
                return Ok(token.value.clone());
            }
        }

        if !force_refresh
            && let Some(token) = state.cached.as_ref().filter(|token| {
                token.expires_at.saturating_duration_since(Instant::now())
                    > TOKEN_EXPIRY_SAFETY_MARGIN
            })
        {
            return Ok(token.value.clone());
        }

        remaining_timeout(deadline)?;
        state.refreshing = true;
        state.last_failure = None;
        drop(state);

        let refreshed = self.refresh(deadline);
        let mut state = self
            .state
            .lock()
            .map_err(|_| TokenFailure::Authentication)?;
        state.refreshing = false;
        state.generation = state.generation.wrapping_add(1);
        match refreshed {
            Ok(token) => {
                let value = token.value.clone();
                state.cached = Some(token);
                state.last_failure = None;
                self.changed.notify_all();
                Ok(value)
            }
            Err(error) => {
                state.cached = None;
                state.last_failure = Some(error);
                self.changed.notify_all();
                Err(error)
            }
        }
    }
}

fn validate_loopback_redirect(redirect: &Url) -> Result<(), GoogleOAuthError> {
    if redirect.scheme() != "http"
        || redirect.host_str() != Some("127.0.0.1")
        || redirect.port().is_none_or(|port| port == 0)
        || redirect.path() != OAUTH_CALLBACK_PATH
        || redirect.username() != ""
        || redirect.password().is_some()
        || redirect.query().is_some()
        || redirect.fragment().is_some()
    {
        return Err(GoogleOAuthError::InvalidConfiguration);
    }
    Ok(())
}

fn encode_form_pairs(values: &BTreeMap<impl AsRef<str>, impl AsRef<str>>) -> String {
    values
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                percent_encode(key.as_ref()),
                percent_encode(value.as_ref())
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn percent_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::{
        GOOGLE_AUTH_URI, GOOGLE_AUTHORIZATION_ENDPOINT, GOOGLE_CALENDAR_MANAGEMENT_SCOPE,
        GOOGLE_PROFILE_SCOPE, GOOGLE_TOKEN_URI, GOOGLE_USERINFO_PROFILE_SCOPE,
        GoogleOAuthAccessTokenProvider, GoogleOAuthClientConfiguration, GoogleOAuthEndpoint,
        GoogleOAuthError, GooglePkce,
    };
    use crate::google_request::HttpMethod;
    use crate::google_runner::{
        GoogleAccessTokenProvider, GoogleHttpClient, GoogleHttpRequest, GoogleHttpResponse,
        HttpFailure, TokenFailure,
    };
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use url::Url;

    const CLIENT_ID: &str = "synthetic.apps.googleusercontent.com";
    const CONFIG: &str = r#"{"installed":{"client_id":"synthetic.apps.googleusercontent.com","client_secret":"synthetic-secret","auth_uri":"https://accounts.google.com/o/oauth2/auth","token_uri":"https://oauth2.googleapis.com/token","redirect_uris":["http://localhost","http://127.0.0.1"]}}"#;

    type RecordedHttpRequest = (
        HttpMethod,
        String,
        BTreeMap<String, String>,
        Option<Vec<u8>>,
    );

    struct FakeHttp {
        responses: Mutex<VecDeque<GoogleHttpResponse>>,
        requests: Mutex<Vec<RecordedHttpRequest>>,
    }

    impl FakeHttp {
        fn new(responses: impl IntoIterator<Item = GoogleHttpResponse>) -> Self {
            Self {
                responses: Mutex::new(responses.into_iter().collect()),
                requests: Mutex::new(Vec::new()),
            }
        }

        fn take_requests(&self) -> Vec<RecordedHttpRequest> {
            std::mem::take(&mut *self.requests.lock().unwrap())
        }
    }

    impl GoogleHttpClient for FakeHttp {
        fn send(
            &self,
            request: &GoogleHttpRequest,
            output_limit: usize,
            cancellation: Option<&dyn crate::google_runner::ReadCancellation>,
        ) -> Result<GoogleHttpResponse, HttpFailure> {
            assert!(cancellation.is_none());
            self.requests.lock().unwrap().push((
                request.method,
                request.url.clone(),
                request.headers.clone(),
                request.body.clone(),
            ));
            let response = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(HttpFailure::Network)?;
            if response.body.len() > output_limit {
                return Err(HttpFailure::OutputTooLarge);
            }
            Ok(response)
        }
    }

    fn response(status_code: u16, body: &str) -> GoogleHttpResponse {
        GoogleHttpResponse {
            status_code,
            headers: BTreeMap::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    fn token_response(access_token: &str, extra: &str) -> GoogleHttpResponse {
        response(
            200,
            &format!(
                r#"{{"access_token":"{access_token}","token_type":"Bearer","expires_in":3600{extra}}}"#
            ),
        )
    }

    fn userinfo_response(subject: &str) -> GoogleHttpResponse {
        response(200, &format!(r#"{{"sub":"{subject}","name":"Demo"}}"#))
    }

    #[test]
    fn pkce_matches_rfc_7636_vector() {
        let pkce = GooglePkce {
            verifier: "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_owned(),
            state: "state".to_owned(),
        };
        assert_eq!(
            pkce.challenge(),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn pkce_creation_uses_independent_urlsafe_32_byte_values() {
        let pkce = GooglePkce::create().unwrap();
        assert_eq!(URL_SAFE_NO_PAD.decode(pkce.verifier()).unwrap().len(), 32);
        assert_eq!(URL_SAFE_NO_PAD.decode(pkce.state()).unwrap().len(), 32);
        assert_ne!(pkce.verifier(), pkce.state());
        assert!(
            pkce.verifier()
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        );
        assert!(
            pkce.state()
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        );
    }

    #[test]
    fn desktop_configuration_accepts_only_valid_installed_clients() {
        let imported = GoogleOAuthClientConfiguration::imported(CONFIG.as_bytes()).unwrap();
        assert_eq!(imported.client_id(), CLIENT_ID);
        assert_eq!(imported.client_secret(), Some("synthetic-secret"));
        let debug = format!("{imported:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("synthetic-secret"));

        let bundled = GoogleOAuthClientConfiguration::bundled(CLIENT_ID).unwrap();
        assert_eq!(bundled.client_secret(), None);
        assert!(GoogleOAuthClientConfiguration::bundled("invalid").is_none());

        let invalid = [
            CONFIG.replace("installed", "web"),
            CONFIG.replace(GOOGLE_AUTH_URI, "https://evil.invalid/oauth"),
            CONFIG.replace(GOOGLE_TOKEN_URI, "https://evil.invalid/token"),
            CONFIG
                .replace("http://localhost", "https://example.invalid")
                .replace("http://127.0.0.1", "https://example.invalid"),
            CONFIG.replace(CLIENT_ID, "invalid.example"),
        ];
        for (index, document) in invalid.into_iter().enumerate() {
            assert_eq!(
                GoogleOAuthClientConfiguration::imported(document.as_bytes()),
                Err(GoogleOAuthError::InvalidConfiguration),
                "invalid client fixture {index}"
            );
        }

        let too_long_id = format!("{}.apps.googleusercontent.com", "x".repeat(1025));
        let too_long = CONFIG.replace(CLIENT_ID, &too_long_id);
        assert!(GoogleOAuthClientConfiguration::imported(too_long.as_bytes()).is_err());
        assert!(GoogleOAuthClientConfiguration::imported(&vec![b' '; 65_537]).is_err());
        assert!(GoogleOAuthClientConfiguration::imported(b"not json").is_err());
    }

    #[test]
    fn authorization_url_and_form_encoding_match_google_parameters() {
        let config = GoogleOAuthClientConfiguration::bundled(CLIENT_ID).unwrap();
        let pkce = GooglePkce {
            verifier: "verifier".to_owned(),
            state: "state-123".to_owned(),
        };
        let redirect = GoogleOAuthEndpoint::loopback_redirect_url(8080).unwrap();
        let url = GoogleOAuthEndpoint::authorization_url(&config, &pkce, &redirect).unwrap();
        assert_eq!(
            url.as_str().split('?').next(),
            Some(GOOGLE_AUTHORIZATION_ENDPOINT)
        );
        assert_eq!(
            url.origin().ascii_serialization(),
            "https://accounts.google.com"
        );
        assert_eq!(url.path(), "/o/oauth2/v2/auth");
        let pairs: BTreeMap<_, _> = url
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        assert_eq!(pairs.get("client_id").map(String::as_str), Some(CLIENT_ID));
        assert_eq!(
            pairs.get("redirect_uri").map(String::as_str),
            Some("http://127.0.0.1:8080/oauth/callback")
        );
        assert_eq!(pairs.get("response_type").map(String::as_str), Some("code"));
        assert_eq!(
            pairs.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(
            pairs.get("code_challenge").map(String::as_str),
            Some(pkce.challenge().as_str())
        );
        assert_eq!(pairs.get("state").map(String::as_str), Some("state-123"));
        assert_eq!(
            pairs.get("access_type").map(String::as_str),
            Some("offline")
        );
        assert_eq!(pairs.get("prompt").map(String::as_str), Some("consent"));
        assert_eq!(
            pairs.get("scope").map(String::as_str),
            Some(
                "https://www.googleapis.com/auth/tasks https://www.googleapis.com/auth/calendar.events https://www.googleapis.com/auth/calendar.calendarlist.readonly openid https://www.googleapis.com/auth/calendar.calendars profile"
            )
        );
        assert_eq!(
            GoogleOAuthEndpoint::requested_scopes().last(),
            Some(&GOOGLE_PROFILE_SCOPE)
        );
        assert!(GoogleOAuthEndpoint::has_profile_scope(&[
            GOOGLE_PROFILE_SCOPE.to_owned()
        ]));
        assert!(GoogleOAuthEndpoint::has_profile_scope(&[
            GOOGLE_USERINFO_PROFILE_SCOPE.to_owned()
        ]));
        assert!(!GoogleOAuthEndpoint::has_profile_scope(&[
            "openid".to_owned()
        ]));
        assert!(
            GoogleOAuthEndpoint::authorization_url(
                &config,
                &pkce,
                &Url::parse("https://example.invalid/oauth/callback").unwrap()
            )
            .is_err()
        );
        assert!(
            GoogleOAuthEndpoint::authorization_url(
                &config,
                &pkce,
                &Url::parse("http://127.0.0.1/oauth/callback").unwrap()
            )
            .is_err()
        );

        let form = GoogleOAuthEndpoint::form(&BTreeMap::from([
            ("client_id".to_owned(), "id+with space".to_owned()),
            ("refresh_token".to_owned(), "x/y%z".to_owned()),
        ]));
        assert_eq!(
            String::from_utf8(form).unwrap(),
            "client_id=id%2Bwith%20space&refresh_token=x%2Fy%25z"
        );
        assert_eq!(GoogleOAuthEndpoint::scopes().len(), 4);
        assert_eq!(
            GOOGLE_CALENDAR_MANAGEMENT_SCOPE,
            "https://www.googleapis.com/auth/calendar.calendars"
        );
    }

    #[test]
    fn callback_requires_exact_loopback_request_state_and_unique_parameters() {
        let valid = "GET /oauth/callback?code=abc%2F123&state=state-123 HTTP/1.1\r\nHost: 127.0.0.1:8080\r\n\r\n";
        assert_eq!(
            GoogleOAuthEndpoint::callback_code(valid, 8080, "state-123").unwrap(),
            "abc/123"
        );

        let invalid = [
            valid.replace("127.0.0.1:8080", "localhost:8080"),
            valid.replace("127.0.0.1:8080", "127.0.0.1:8081"),
            valid.replace("GET", "POST"),
            valid.replace("/oauth/callback?", "/other?"),
            valid.replace("state-123", "wrong-state"),
            valid.replace("&state=state-123", "&state=state-123&state=state-123"),
            valid.replace("&state=state-123", "&state=state-123&%73tate=state-123"),
            valid.replace("?code=abc%2F123", "?error=access_denied&code=abc%2F123"),
            valid.replace("\r\n\r\n", "\r\n\r\nbody"),
            valid.replace("\r\n\r\n", "\r\nHost: 127.0.0.1:8080\r\n\r\n"),
            valid.replace("code=abc%2F123", "code="),
        ];
        for (index, request) in invalid.into_iter().enumerate() {
            assert_eq!(
                GoogleOAuthEndpoint::callback_code(&request, 8080, "state-123"),
                Err(GoogleOAuthError::Authentication),
                "invalid callback fixture {index}: {request}"
            );
        }
        assert!(
            GoogleOAuthEndpoint::callback_code(
                &format!("{}x", " ".repeat(8192)),
                8080,
                "state-123"
            )
            .is_err()
        );
        assert!(GoogleOAuthEndpoint::callback_code(valid, 0, "state-123").is_err());
        assert!(GoogleOAuthEndpoint::callback_code(valid, 8080, "").is_err());
    }

    #[test]
    fn loopback_redirect_is_fixed_to_localhost_callback() {
        assert_eq!(
            GoogleOAuthEndpoint::loopback_redirect_url(8080)
                .unwrap()
                .as_str(),
            "http://127.0.0.1:8080/oauth/callback"
        );
        assert!(GoogleOAuthEndpoint::loopback_redirect_url(0).is_err());
    }

    #[test]
    fn authorization_code_exchange_sends_pkce_form_and_binds_the_google_subject() {
        let scopes = GoogleOAuthEndpoint::scopes().join(" ");
        let http = FakeHttp::new([
            token_response(
                "access-one",
                &format!(",\"refresh_token\":\"refresh-one\",\"scope\":\"{scopes}\""),
            ),
            userinfo_response("subject-one"),
        ]);
        let configuration = GoogleOAuthClientConfiguration::imported(CONFIG.as_bytes()).unwrap();
        let pkce = GooglePkce {
            verifier: "synthetic-verifier".to_owned(),
            state: "synthetic-state".to_owned(),
        };
        let redirect = GoogleOAuthEndpoint::loopback_redirect_url(8080).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);

        let credential = GoogleOAuthEndpoint::exchange_authorization_code(
            &http,
            &configuration,
            "code+/=",
            &pkce,
            &redirect,
            deadline,
        )
        .unwrap();

        assert_eq!(credential.client_id, CLIENT_ID);
        assert_eq!(credential.subject, "subject-one");
        assert_eq!(credential.refresh_token, "refresh-one");
        assert_eq!(
            credential.granted_scopes,
            GoogleOAuthEndpoint::scopes()
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );

        let requests = http.take_requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].0, HttpMethod::Post);
        assert_eq!(requests[0].1, GOOGLE_TOKEN_URI);
        assert_eq!(
            requests[0].2.get("content-type").map(String::as_str),
            Some("application/x-www-form-urlencoded")
        );
        let form: BTreeMap<_, _> = url::form_urlencoded::parse(requests[0].3.as_ref().unwrap())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        assert_eq!(form.get("client_id").map(String::as_str), Some(CLIENT_ID));
        assert_eq!(
            form.get("client_secret").map(String::as_str),
            Some("synthetic-secret")
        );
        assert_eq!(form.get("code").map(String::as_str), Some("code+/="));
        assert_eq!(
            form.get("code_verifier").map(String::as_str),
            Some("synthetic-verifier")
        );
        assert_eq!(
            form.get("redirect_uri").map(String::as_str),
            Some("http://127.0.0.1:8080/oauth/callback")
        );
        assert_eq!(
            form.get("grant_type").map(String::as_str),
            Some("authorization_code")
        );
        assert_eq!(requests[1].0, HttpMethod::Get);
        assert_eq!(
            requests[1].1,
            "https://openidconnect.googleapis.com/v1/userinfo"
        );
        assert_eq!(
            requests[1].2.get("authorization").map(String::as_str),
            Some("Bearer access-one")
        );
    }

    #[test]
    fn authorization_code_exchange_rejects_missing_scope_or_refresh_token() {
        let scopes = GoogleOAuthEndpoint::scopes().join(" ");
        let fixtures = [
            ",\"refresh_token\":\"refresh-one\"".to_owned(),
            format!(",\"scope\":\"{scopes}\""),
        ];
        let configuration = GoogleOAuthClientConfiguration::bundled(CLIENT_ID).unwrap();
        let pkce = GooglePkce {
            verifier: "verifier".to_owned(),
            state: "state".to_owned(),
        };
        let redirect = GoogleOAuthEndpoint::loopback_redirect_url(8080).unwrap();

        for extra in fixtures {
            let http = FakeHttp::new([token_response("access", &extra)]);
            assert!(matches!(
                GoogleOAuthEndpoint::exchange_authorization_code(
                    &http,
                    &configuration,
                    "code",
                    &pkce,
                    &redirect,
                    Instant::now() + Duration::from_secs(5),
                ),
                Err(TokenFailure::Authentication)
            ));
            assert_eq!(http.take_requests().len(), 1);
        }
    }

    #[test]
    fn refreshed_access_tokens_are_cached_and_bound_to_the_same_subject() {
        let http = Arc::new(FakeHttp::new([
            token_response("access-one", ""),
            userinfo_response("subject-one"),
            token_response("access-two", ""),
            userinfo_response("subject-one"),
        ]));
        let configuration = GoogleOAuthClientConfiguration::bundled(CLIENT_ID).unwrap();
        let credential = crate::google_credentials::GoogleOAuthCredential::new(
            CLIENT_ID.to_owned(),
            "subject-one".to_owned(),
            "refresh-one".to_owned(),
        );
        let provider = GoogleOAuthAccessTokenProvider::new(configuration, credential, http.clone());
        let deadline = || Instant::now() + Duration::from_secs(5);

        assert_eq!(
            provider.access_token(false, deadline()).unwrap(),
            "access-one"
        );
        assert_eq!(
            provider.access_token(false, deadline()).unwrap(),
            "access-one"
        );
        assert_eq!(http.take_requests().len(), 2);
        assert_eq!(
            provider.access_token(true, deadline()).unwrap(),
            "access-two"
        );
        assert_eq!(http.take_requests().len(), 2);
    }

    #[test]
    fn refreshed_token_is_rejected_if_the_subject_changes() {
        let http = Arc::new(FakeHttp::new([
            token_response("access-one", ""),
            userinfo_response("different-subject"),
        ]));
        let configuration = GoogleOAuthClientConfiguration::bundled(CLIENT_ID).unwrap();
        let credential = crate::google_credentials::GoogleOAuthCredential::new(
            CLIENT_ID.to_owned(),
            "subject-one".to_owned(),
            "refresh-one".to_owned(),
        );
        let provider = GoogleOAuthAccessTokenProvider::new(configuration, credential, http);

        assert_eq!(
            provider.access_token(false, Instant::now() + Duration::from_secs(5)),
            Err(TokenFailure::Authentication)
        );
    }

    #[test]
    fn oauth_debug_output_redacts_access_and_refresh_tokens() {
        let token = super::GoogleOAuthToken {
            access_token: "access-secret".to_owned(),
            refresh_token: Some("refresh-secret".to_owned()),
            expires_in: Duration::from_secs(3600),
            scopes: Some(vec!["openid".to_owned()]),
        };
        let debug = format!("{token:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("access-secret"));
        assert!(!debug.contains("refresh-secret"));
    }
}
