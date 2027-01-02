use std::time::Duration;

use reqwest::Client;
use reqwest::header;
use serde::Deserialize;
use smf_core::core::error::AppError;
use smf_core::storage::BoxFuture;

const DEFAULT_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const DEFAULT_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const DEFAULT_USERINFO_URL: &str = "https://openidconnect.googleapis.com/v1/userinfo";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GoogleUserInfo {
    pub sub: String,
    pub email: String,
    #[serde(default)]
    pub email_verified: bool,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub picture: Option<String>,
}

pub trait GoogleOAuthClient: Send + Sync {
    fn authorize_url(
        &self,
        client_id: &str,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
    ) -> String;

    fn exchange_and_fetch_user<'a>(
        &'a self,
        code: &'a str,
        code_verifier: &'a str,
        redirect_uri: &'a str,
        client_id: &'a str,
        client_secret: &'a str,
    ) -> BoxFuture<'a, Result<GoogleUserInfo, AppError>>;
}

#[derive(Clone)]
pub struct HttpGoogleOAuthClient {
    http: Client,
    auth_url: String,
    token_url: String,
    userinfo_url: String,
}

impl HttpGoogleOAuthClient {
    pub fn new() -> Result<Self, AppError> {
        Self::with_endpoints(DEFAULT_AUTH_URL, DEFAULT_TOKEN_URL, DEFAULT_USERINFO_URL)
    }

    pub fn with_endpoints(
        auth_url: impl Into<String>,
        token_url: impl Into<String>,
        userinfo_url: impl Into<String>,
    ) -> Result<Self, AppError> {
        let http = Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| AppError::Internal(format!("failed to build OAuth HTTP client: {e}")))?;
        Ok(Self {
            http,
            auth_url: auth_url.into(),
            token_url: token_url.into(),
            userinfo_url: userinfo_url.into(),
        })
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
}

impl GoogleOAuthClient for HttpGoogleOAuthClient {
    fn authorize_url(
        &self,
        client_id: &str,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
    ) -> String {
        let params = [
            ("client_id", client_id),
            ("redirect_uri", redirect_uri),
            ("response_type", "code"),
            ("scope", "openid email profile"),
            ("state", state),
            ("code_challenge", code_challenge),
            ("code_challenge_method", "S256"),
            ("prompt", "select_account"),
        ];
        let query = encode_form(&params);
        let sep = if self.auth_url.contains('?') { '&' } else { '?' };
        format!("{}{sep}{query}", self.auth_url)
    }

    fn exchange_and_fetch_user<'a>(
        &'a self,
        code: &'a str,
        code_verifier: &'a str,
        redirect_uri: &'a str,
        client_id: &'a str,
        client_secret: &'a str,
    ) -> BoxFuture<'a, Result<GoogleUserInfo, AppError>> {
        Box::pin(async move {
            let form_body = encode_form(&[
                ("code", code),
                ("client_id", client_id),
                ("client_secret", client_secret),
                ("redirect_uri", redirect_uri),
                ("grant_type", "authorization_code"),
                ("code_verifier", code_verifier),
            ]);

            let token_res = self
                .http
                .post(&self.token_url)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(form_body)
                .send()
                .await
                .map_err(|e| AppError::Unauthorized(format!("google token exchange failed: {e}")))?;

            if !token_res.status().is_success() {
                let status = token_res.status();
                let body = token_res.text().await.unwrap_or_default();
                tracing::warn!(%status, body = %body, "Google OAuth token exchange returned error");
                return Err(AppError::Unauthorized(
                    "google token exchange rejected".to_owned(),
                ));
            }

            let token: TokenResponse = token_res
                .json()
                .await
                .map_err(|e| AppError::Unauthorized(format!("invalid google token response: {e}")))?;

            let user_res = self
                .http
                .get(&self.userinfo_url)
                .bearer_auth(&token.access_token)
                .send()
                .await
                .map_err(|e| AppError::Unauthorized(format!("google userinfo request failed: {e}")))?;

            if !user_res.status().is_success() {
                let status = user_res.status();
                let body = user_res.text().await.unwrap_or_default();
                tracing::warn!(%status, body = %body, "Google OAuth userinfo returned error");
                return Err(AppError::Unauthorized(
                    "google userinfo request rejected".to_owned(),
                ));
            }

            let info: GoogleUserInfo = user_res
                .json()
                .await
                .map_err(|e| AppError::Unauthorized(format!("invalid google userinfo response: {e}")))?;

            Ok(info)
        })
    }
}

pub fn encode_form(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (idx, (k, v)) in pairs.iter().enumerate() {
        if idx > 0 {
            out.push('&');
        }
        percent_encode_into(k, &mut out);
        out.push('=');
        percent_encode_into(v, &mut out);
    }
    out
}

fn percent_encode_into(input: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
    }
}
