use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::{
    blocking::{Client, Response},
    redirect::Policy,
    StatusCode,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use url::Url;
use uuid::Uuid;

const AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
const REVOKE_ENDPOINT: &str = "https://oauth2.googleapis.com/revoke";
pub(super) const SCOPE: &str = "https://www.googleapis.com/auth/drive";
pub(super) const PERSONAL_SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";
const UNREACHABLE: &str = "Не удалось связаться с Google. Проверьте доступ к сети.";

#[derive(Deserialize, Serialize)]
pub(super) struct ClientConfig {
    client_id: String,
    client_secret: Option<String>,
}

impl ClientConfig {
    pub(super) fn read(path: &Path) -> Result<Self, &'static str> {
        #[derive(Deserialize)]
        struct ConfigFile {
            installed: ClientConfig,
        }
        const INVALID_CONFIG: &str = "Нужен JSON клиента Google OAuth типа Desktop app.";
        let bytes = fs::read(path).map_err(|_| {
            "Укажите JSON клиента Google OAuth для FEOMS в google-client.json или FEOMS_GOOGLE_CLIENT_CONFIG."
        })?;
        let ConfigFile { installed } =
            serde_json::from_slice(&bytes).map_err(|_| INVALID_CONFIG)?;
        if !installed.client_id.ends_with(".apps.googleusercontent.com")
            || installed.client_id.chars().any(char::is_whitespace)
            || installed
                .client_secret
                .as_ref()
                .is_some_and(|secret| secret.trim().is_empty())
        {
            return Err(INVALID_CONFIG);
        }
        Ok(installed)
    }

    fn form(&self) -> Vec<(&'static str, &str)> {
        let mut form = vec![("client_id", self.client_id.as_str())];
        if let Some(client_secret) = &self.client_secret {
            form.push(("client_secret", client_secret));
        }
        form
    }
}

pub(super) struct Authorization {
    pub(super) url: Url,
    pub(super) state: String,
    pub(super) verifier: String,
}

impl Authorization {
    pub(super) fn new(client: &ClientConfig, redirect_uri: &str) -> Self {
        let state = random_parameter();
        let verifier = random_parameter();
        let challenge = pkce_challenge(&verifier);
        let mut url = Url::parse(AUTH_ENDPOINT).expect("valid Google authorization endpoint");
        url.query_pairs_mut().extend_pairs([
            ("client_id", client.client_id.as_str()),
            ("redirect_uri", redirect_uri),
            ("response_type", "code"),
            (
                "scope",
                concat!(
                    "https://www.googleapis.com/auth/drive",
                    " ",
                    "https://www.googleapis.com/auth/drive.appdata"
                ),
            ),
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        Self {
            url,
            state,
            verifier,
        }
    }
}

fn random_parameter() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub(super) struct Google {
    client: Client,
    token_endpoint: String,
    revoke_endpoint: String,
}

impl Google {
    pub(super) fn new() -> Result<Self, &'static str> {
        Self::with_endpoints(TOKEN_ENDPOINT.into(), REVOKE_ENDPOINT.into())
    }

    fn with_endpoints(
        token_endpoint: String,
        revoke_endpoint: String,
    ) -> Result<Self, &'static str> {
        let client = Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(Policy::none())
            .build()
            .map_err(|_| UNREACHABLE)?;
        Ok(Self {
            client,
            token_endpoint,
            revoke_endpoint,
        })
    }

    pub(super) fn exchange(
        &self,
        client: &ClientConfig,
        redirect_uri: &str,
        code: &str,
        verifier: &str,
    ) -> Result<TokenResponse, TokenError> {
        let mut form = client.form();
        form.extend([
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ]);
        self.request_token(form)
    }

    pub(super) fn refresh(
        &self,
        client: &ClientConfig,
        refresh_token: &str,
    ) -> Result<TokenResponse, TokenError> {
        let mut form = client.form();
        form.extend([
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ]);
        self.request_token(form)
    }

    fn request_token(&self, form: Vec<(&'static str, &str)>) -> Result<TokenResponse, TokenError> {
        let response = self
            .client
            .post(&self.token_endpoint)
            .form(&form)
            .send()
            .map_err(|_| TokenError::Unreachable)?;
        if response.status().is_success() {
            return response.json().map_err(|_| TokenError::Incomplete);
        }
        if is_oauth_error(response, "invalid_grant") {
            return Err(TokenError::InvalidGrant);
        }
        Err(TokenError::Rejected)
    }

    pub(super) fn revoke(&self, refresh_token: &str) -> Result<(), &'static str> {
        let response = self
            .client
            .post(&self.revoke_endpoint)
            .form(&[("token", refresh_token)])
            .send()
            .map_err(|_| {
                "Google не подтвердил отключение. Проверьте доступ к сети и повторите попытку."
            })?;
        if response.status().is_success() || is_oauth_error(response, "invalid_token") {
            return Ok(());
        }
        Err("Google не подтвердил отключение. Повторите попытку позже.")
    }
}

fn is_oauth_error(response: Response, code: &str) -> bool {
    #[derive(Deserialize)]
    struct ErrorBody {
        error: String,
    }
    response.status() == StatusCode::BAD_REQUEST
        && response
            .json::<ErrorBody>()
            .is_ok_and(|body| body.error == code)
}

#[derive(Deserialize)]
pub(super) struct TokenResponse {
    access_token: String,
    expires_in: u64,
    token_type: String,
    refresh_token: Option<String>,
    pub(super) scope: Option<String>,
}

impl TokenResponse {
    pub(super) fn into_tokens(
        self,
        require_scope: bool,
    ) -> Result<(AccessToken, Option<String>), TokenError> {
        let has_required_scope = self.scope.as_deref().map_or(!require_scope, |scope| {
            scope
                .split_ascii_whitespace()
                .any(|granted| granted == SCOPE)
        });
        if !has_required_scope {
            return Err(TokenError::MissingScope);
        }
        if self.access_token.is_empty()
            || self.expires_in == 0
            || !self.token_type.eq_ignore_ascii_case("Bearer")
        {
            return Err(TokenError::Incomplete);
        }
        let ttl = Duration::from_secs(self.expires_in);
        let fresh_until = Instant::now()
            .checked_add(ttl - (ttl / 2).min(Duration::from_secs(60)))
            .ok_or(TokenError::Incomplete)?;
        let access = AccessToken {
            value: self.access_token,
            fresh_until,
        };
        Ok((access, self.refresh_token.filter(|value| !value.is_empty())))
    }
}

pub(super) struct AccessToken {
    pub(super) value: String,
    fresh_until: Instant,
}

impl AccessToken {
    pub(super) fn is_fresh(&self) -> bool {
        Instant::now() < self.fresh_until
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum TokenError {
    Unreachable,
    Rejected,
    InvalidGrant,
    Incomplete,
    MissingScope,
}

impl TokenError {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Unreachable => UNREACHABLE,
            Self::Rejected => "Google отклонил запрос доступа. Проверьте настройки Google OAuth.",
            Self::InvalidGrant => {
                "Срок доступа Google Диска истёк или доступ отозван. Подключите Google Диск снова."
            }
            Self::Incomplete => "Google вернул неполные данные доступа.",
            Self::MissingScope => {
                "Разрешите FEOMS доступ к файлам Google Диска и повторите подключение."
            }
        }
    }
}

#[cfg(test)]
mod tests;
