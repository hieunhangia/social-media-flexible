use std::sync::Arc;

use axum::Extension;
use axum::Json;
use axum::extract::Query;
use axum::extract::Request;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::HeaderValue;
use axum::http::Method;
use axum::http::header;
use axum::middleware::Next;
use axum::response::IntoResponse;
use axum::response::Redirect;
use axum::response::Response;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde::Serialize;
use tower_http::cors::AllowOrigin;
use tower_http::cors::CorsLayer;
use uuid::Uuid;

use crate::ApiError;
use crate::api::state::AppState;
use crate::config::AppConfig;
use crate::crypto::constant_time_eq;
use crate::crypto::random_token_b64url;
use crate::crypto::sha256_bytes;
use crate::crypto::sha256_hex;
use crate::crypto::sign_hmac_b64url;
use crate::crypto::verify_hmac_b64url;
use smf_core::AppError;
use smf_core::core::models::now_epoch_ms;

pub const SESSION_COOKIE_NAME: &str = "smf_session";
pub const OAUTH_STATE_COOKIE_NAME: &str = "smf_oauth_state";
const OAUTH_STATE_DOMAIN: &[u8] = b"smf-oauth-state-v1:";
const OAUTH_STATE_TTL_SECS: i64 = 600;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthUser {
    pub id: Uuid,
    pub email: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub is_admin: bool,
}

#[derive(Debug, Serialize)]
pub struct AuthMeResponse {
    pub authenticated: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub access_denied: bool,
    pub user: Option<AuthUser>,
}

#[derive(Debug, Serialize)]
pub struct LogoutResponse {
    pub ok: bool,
}

#[derive(Debug, Deserialize)]
pub struct GoogleLoginQuery {
    #[serde(default)]
    pub next: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct GoogleCallbackQuery {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct OAuthStatePayload {
    state: String,
    code_verifier: String,
    redirect_uri: String,
    return_to: String,
    exp: i64,
}

async fn is_email_authorized(state: &AppState, email: &str) -> Result<(bool, bool), AppError> {
    let is_admin = state.config.is_admin_email(email);
    if is_admin {
        return Ok((true, true));
    }
    let allowed = state.db.is_email_whitelisted(email).await?;
    Ok((allowed, false))
}

pub async fn auth_me(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    let Some(raw_token) = extract_cookie(&headers, SESSION_COOKIE_NAME) else {
        return Ok(Json(AuthMeResponse {
            authenticated: false,
            access_denied: false,
            user: None,
        })
        .into_response());
    };

    let token_hash = sha256_hex(raw_token.as_bytes());
    let now_ms = now_epoch_ms();
    let Some(user) = state.db.get_session_user(&token_hash, now_ms).await? else {
        let secure = should_use_secure_cookie(&state.config, &headers);
        let mut res = Json(AuthMeResponse {
            authenticated: false,
            access_denied: false,
            user: None,
        })
        .into_response();
        append_set_cookie(&mut res, &build_clear_session_cookie(secure));
        return Ok(res);
    };

    let (authorized, is_admin) = is_email_authorized(&state, &user.email).await?;
    if !authorized {
        let _ = state.db.delete_session(&token_hash).await;
        let secure = should_use_secure_cookie(&state.config, &headers);
        let mut res = Json(AuthMeResponse {
            authenticated: false,
            access_denied: true,
            user: None,
        })
        .into_response();
        append_set_cookie(&mut res, &build_clear_session_cookie(secure));
        return Ok(res);
    }

    Ok(Json(AuthMeResponse {
        authenticated: true,
        access_denied: false,
        user: Some(AuthUser {
            id: user.id,
            email: user.email,
            name: user.name,
            avatar_url: user.avatar_url,
            is_admin,
        }),
    })
    .into_response())
}

pub async fn google_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<GoogleLoginQuery>,
) -> Response {
    let oauth_state = random_token_b64url();
    let code_verifier = random_token_b64url();
    let code_challenge = URL_SAFE_NO_PAD.encode(sha256_bytes(code_verifier.as_bytes()));
    let redirect_uri = resolve_redirect_uri(&state.config, &headers);
    let return_to = sanitize_return_to(query.next.as_deref());
    let exp = (now_epoch_ms() / 1000).saturating_add(OAUTH_STATE_TTL_SECS);

    let payload = OAuthStatePayload {
        state: oauth_state.clone(),
        code_verifier,
        redirect_uri: redirect_uri.clone(),
        return_to,
        exp,
    };

    let payload_json = match serde_json::to_vec(&payload) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::error!("Failed to serialize OAuth state: {err}");
            return Redirect::to("/login?error=auth_failed").into_response();
        }
    };
    let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_json);
    let sig_b64 = sign_hmac_b64url(
        &state.config.session_secret,
        OAUTH_STATE_DOMAIN,
        payload_b64.as_bytes(),
    );
    let cookie_value = format!("{payload_b64}.{sig_b64}");

    let auth_url = state.oauth.authorize_url(
        &state.config.google_client_id,
        &redirect_uri,
        &oauth_state,
        &code_challenge,
    );

    let secure = should_use_secure_cookie(&state.config, &headers);
    let mut res = Redirect::to(&auth_url).into_response();
    append_set_cookie(&mut res, &build_oauth_state_cookie(&cookie_value, secure));
    res
}

pub async fn google_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<GoogleCallbackQuery>,
) -> Response {
    let secure = should_use_secure_cookie(&state.config, &headers);
    let clear_state_cookie = build_clear_oauth_state_cookie(secure);

    let redirect_with_clear = |location: &str, also_clear_session: bool| {
        let mut res = Redirect::to(location).into_response();
        append_set_cookie(&mut res, &clear_state_cookie);
        if also_clear_session {
            append_set_cookie(&mut res, &build_clear_session_cookie(secure));
        }
        res
    };

    if query.error.is_some() {
        return redirect_with_clear("/login", false);
    }

    let (Some(code), Some(returned_state)) = (query.code.as_deref(), query.state.as_deref()) else {
        return redirect_with_clear("/login?error=auth_failed", false);
    };
    let Some(raw_state_cookie) = extract_cookie(&headers, OAUTH_STATE_COOKIE_NAME) else {
        return redirect_with_clear("/login?error=auth_failed", false);
    };
    let Some((payload_b64, sig_b64)) = raw_state_cookie.split_once('.') else {
        return redirect_with_clear("/login?error=auth_failed", false);
    };

    if !verify_hmac_b64url(
        &state.config.session_secret,
        OAUTH_STATE_DOMAIN,
        payload_b64.as_bytes(),
        sig_b64,
    ) {
        return redirect_with_clear("/login?error=auth_failed", false);
    }

    let Ok(payload_bytes) = URL_SAFE_NO_PAD.decode(payload_b64) else {
        return redirect_with_clear("/login?error=auth_failed", false);
    };
    let Ok(payload) = serde_json::from_slice::<OAuthStatePayload>(&payload_bytes) else {
        return redirect_with_clear("/login?error=auth_failed", false);
    };

    let now_secs = now_epoch_ms() / 1000;
    if now_secs >= payload.exp
        || !constant_time_eq(returned_state.as_bytes(), payload.state.as_bytes())
    {
        return redirect_with_clear("/login?error=auth_failed", false);
    }

    let user_info = match state
        .oauth
        .exchange_and_fetch_user(
            code,
            &payload.code_verifier,
            &payload.redirect_uri,
            &state.config.google_client_id,
            &state.config.google_client_secret,
        )
        .await
    {
        Ok(info) => info,
        Err(err) => {
            tracing::warn!("Google OAuth login failed: {err}");
            return redirect_with_clear("/login?error=auth_failed", false);
        }
    };

    let email = user_info.email.trim().to_ascii_lowercase();
    if email.is_empty() || user_info.sub.trim().is_empty() || !user_info.email_verified {
        return redirect_with_clear("/login?error=access_denied", true);
    }

    let (authorized, _) = match is_email_authorized(&state, &email).await {
        Ok(pair) => pair,
        Err(err) => {
            tracing::error!("Failed to verify email authorization: {err}");
            return redirect_with_clear("/login?error=auth_failed", false);
        }
    };
    if !authorized {
        return redirect_with_clear("/login?error=access_denied", true);
    }

    let user = match state
        .db
        .upsert_google_user(
            user_info.sub.trim(),
            &email,
            user_info.name.as_deref(),
            user_info.picture.as_deref(),
        )
        .await
    {
        Ok(user) => user,
        Err(err) => {
            tracing::error!("Failed to upsert user record: {err}");
            return redirect_with_clear("/login?error=auth_failed", false);
        }
    };

    let raw_session = random_token_b64url();
    let token_hash = sha256_hex(raw_session.as_bytes());
    let ttl_ms = i64::try_from(state.config.session_ttl_seconds)
        .unwrap_or(2_592_000)
        .saturating_mul(1000);
    let expires_at_ms = now_epoch_ms().saturating_add(ttl_ms);

    if let Err(err) = state
        .db
        .create_session(&token_hash, user.id, expires_at_ms)
        .await
    {
        tracing::error!("Failed to persist session: {err}");
        return redirect_with_clear("/login?error=auth_failed", false);
    }

    let return_to = sanitize_return_to(Some(&payload.return_to));
    let mut res = Redirect::to(&return_to).into_response();
    append_set_cookie(&mut res, &clear_state_cookie);
    append_set_cookie(
        &mut res,
        &build_session_cookie(&raw_session, state.config.session_ttl_seconds, secure),
    );
    res
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    verify_csrf_origin(&Method::POST, &headers, &state.config)?;
    if let Some(raw_token) = extract_cookie(&headers, SESSION_COOKIE_NAME) {
        let token_hash = sha256_hex(raw_token.as_bytes());
        let _ = state.db.delete_session(&token_hash).await;
    }
    let secure = should_use_secure_cookie(&state.config, &headers);
    let mut res = Json(LogoutResponse { ok: true }).into_response();
    append_set_cookie(&mut res, &build_clear_session_cookie(secure));
    Ok(res)
}

pub async fn require_auth(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    verify_csrf_origin(req.method(), req.headers(), &state.config)?;

    let raw_token = extract_cookie(req.headers(), SESSION_COOKIE_NAME)
        .ok_or_else(|| AppError::Unauthorized("missing session".to_owned()))?;
    let token_hash = sha256_hex(raw_token.as_bytes());
    let now_ms = now_epoch_ms();
    let user = state
        .db
        .get_session_user(&token_hash, now_ms)
        .await?
        .ok_or_else(|| AppError::Unauthorized("invalid or expired session".to_owned()))?;

    let (authorized, is_admin) = is_email_authorized(&state, &user.email).await?;
    if !authorized {
        let _ = state.db.delete_session(&token_hash).await;
        let secure = should_use_secure_cookie(&state.config, req.headers());
        let mut res = ApiError::forbidden().into_response();
        append_set_cookie(&mut res, &build_clear_session_cookie(secure));
        return Ok(res);
    }

    req.extensions_mut().insert(AuthUser {
        id: user.id,
        email: user.email,
        name: user.name,
        avatar_url: user.avatar_url,
        is_admin,
    });

    Ok(next.run(req).await)
}

pub async fn require_admin(
    Extension(user): Extension<AuthUser>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if !user.is_admin {
        return Err(ApiError::forbidden());
    }
    Ok(next.run(req).await)
}

pub fn verify_csrf_origin(
    method: &Method,
    headers: &HeaderMap,
    config: &AppConfig,
) -> Result<(), ApiError> {
    if !matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        return Ok(());
    }

    let Some(origin_raw) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return Ok(());
    };
    let origin = origin_raw.trim().trim_end_matches('/');
    if origin.is_empty() {
        return Ok(());
    }

    for header_name in ["x-forwarded-host", "host"] {
        let Some(raw) = headers.get(header_name).and_then(|v| v.to_str().ok()) else {
            continue;
        };
        let Some(host) = raw.split(',').next().map(str::trim).filter(|h| !h.is_empty()) else {
            continue;
        };
        if origin.eq_ignore_ascii_case(&format!("https://{host}"))
            || origin.eq_ignore_ascii_case(&format!("http://{host}"))
        {
            return Ok(());
        }
    }

    if config
        .public_base_url
        .as_deref()
        .is_some_and(|base| origin.eq_ignore_ascii_case(base.trim_end_matches('/')))
    {
        return Ok(());
    }

    if config
        .allowed_origins
        .iter()
        .any(|allowed| origin.eq_ignore_ascii_case(allowed.trim_end_matches('/')))
    {
        return Ok(());
    }

    Err(ApiError::forbidden())
}

pub fn build_cors_layer(allowed_origins: Vec<String>) -> CorsLayer {
    let normalized_origins: Arc<Vec<String>> = Arc::new(
        allowed_origins
            .into_iter()
            .filter_map(|raw| {
                let trimmed = raw.trim().trim_end_matches('/');
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_ascii_lowercase())
                }
            })
            .collect(),
    );

    CorsLayer::new()
        .allow_credentials(true)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([header::CONTENT_TYPE, header::RANGE])
        .expose_headers([
            header::CONTENT_DISPOSITION,
            header::CONTENT_LENGTH,
            header::ACCEPT_RANGES,
        ])
        .allow_origin(AllowOrigin::predicate(move |origin, _| {
            is_allowed_origin(origin.as_bytes(), &normalized_origins)
        }))
}

fn is_allowed_origin(origin: &[u8], configured_origins: &[String]) -> bool {
    let Ok(origin) = std::str::from_utf8(origin) else {
        return false;
    };
    configured_origins
        .iter()
        .any(|allowed| origin.eq_ignore_ascii_case(allowed))
}

pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for raw_header in headers.get_all(header::COOKIE) {
        let Ok(cookie_str) = raw_header.to_str() else {
            continue;
        };
        for pair in cookie_str.split(';') {
            let trimmed = pair.trim();
            if let Some((k, v)) = trimmed.split_once('=')
                && k.trim() == name
            {
                let value = v.trim();
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
    }
    None
}

fn effective_proto(config: &AppConfig, headers: &HeaderMap) -> &'static str {
    if let Some(xfp) = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
    {
        let first = xfp.split(',').next().unwrap_or("").trim();
        if first.eq_ignore_ascii_case("https") {
            return "https";
        }
        if first.eq_ignore_ascii_case("http") {
            return "http";
        }
    }
    if config
        .google_redirect_uri
        .as_deref()
        .is_some_and(|u| u.starts_with("https://"))
        || config
            .public_base_url
            .as_deref()
            .is_some_and(|u| u.starts_with("https://"))
    {
        return "https";
    }
    "http"
}

fn should_use_secure_cookie(config: &AppConfig, headers: &HeaderMap) -> bool {
    effective_proto(config, headers) == "https"
}

fn request_host(headers: &HeaderMap) -> Option<&str> {
    if let Some(xfh) = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
    {
        let first = xfh.split(',').next().unwrap_or("").trim();
        if !first.is_empty() {
            return Some(first);
        }
    }
    headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|h| !h.is_empty())
}

fn resolve_redirect_uri(config: &AppConfig, headers: &HeaderMap) -> String {
    if let Some(explicit) = config.google_redirect_uri.as_deref() {
        return explicit.trim_end_matches('/').to_owned();
    }
    if let Some(base) = config.public_base_url.as_deref() {
        return format!("{}/api/auth/google/callback", base.trim_end_matches('/'));
    }
    let proto = effective_proto(config, headers);
    let host = request_host(headers).unwrap_or("127.0.0.1:8787");
    format!("{proto}://{host}/api/auth/google/callback")
}

pub fn sanitize_return_to(raw: Option<&str>) -> String {
    let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "/".to_owned();
    };
    if !value.starts_with('/')
        || value.starts_with("//")
        || value.contains('\\')
        || value.chars().any(|c| c.is_control())
    {
        return "/".to_owned();
    }
    if value.starts_with("/login") || value.starts_with("/api/") {
        return "/".to_owned();
    }
    value.to_owned()
}

fn build_session_cookie(token: &str, max_age_secs: u64, secure: bool) -> String {
    let sec = if secure { "; Secure" } else { "" };
    format!("{SESSION_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}{sec}")
}

fn build_clear_session_cookie(secure: bool) -> String {
    let sec = if secure { "; Secure" } else { "" };
    format!("{SESSION_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{sec}")
}

fn build_oauth_state_cookie(value: &str, secure: bool) -> String {
    let sec = if secure { "; Secure" } else { "" };
    format!(
        "{OAUTH_STATE_COOKIE_NAME}={value}; Path=/api/auth/google; HttpOnly; SameSite=Lax; Max-Age={OAUTH_STATE_TTL_SECS}{sec}"
    )
}

fn build_clear_oauth_state_cookie(secure: bool) -> String {
    let sec = if secure { "; Secure" } else { "" };
    format!("{OAUTH_STATE_COOKIE_NAME}=; Path=/api/auth/google; HttpOnly; SameSite=Lax; Max-Age=0{sec}")
}

fn append_set_cookie(res: &mut Response, cookie: &str) {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        res.headers_mut().append(header::SET_COOKIE, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_return_to_rejects_open_redirects() {
        assert_eq!(sanitize_return_to(None), "/");
        assert_eq!(sanitize_return_to(Some("")), "/");
        assert_eq!(sanitize_return_to(Some("/")), "/");
        assert_eq!(
            sanitize_return_to(Some("/?url=https%3A%2F%2Fyoutube.com%2Fwatch%3Fv%3D1")),
            "/?url=https%3A%2F%2Fyoutube.com%2Fwatch%3Fv%3D1"
        );
        assert_eq!(
            sanitize_return_to(Some("/admin/white-list-email")),
            "/admin/white-list-email"
        );
        assert_eq!(sanitize_return_to(Some("https://evil.com")), "/");
        assert_eq!(sanitize_return_to(Some("//evil.com/path")), "/");
        assert_eq!(sanitize_return_to(Some("/\\evil.com")), "/");
        assert_eq!(sanitize_return_to(Some("/login?error=x")), "/");
        assert_eq!(sanitize_return_to(Some("/api/auth/logout")), "/");
        assert_eq!(sanitize_return_to(Some("/foo\r\nbar")), "/");
    }
}
