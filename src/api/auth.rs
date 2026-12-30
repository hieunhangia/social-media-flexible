use std::sync::Arc;

use axum::extract::Request;
use axum::extract::State;
use axum::http::Method;
use axum::http::header;
use axum::middleware::Next;
use axum::response::Response;
use tower_http::cors::AllowOrigin;
use tower_http::cors::CorsLayer;

use crate::api::state::AppState;
use crate::core::error::AppError;

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let lhs = a.get(i).copied().unwrap_or(0);
        let rhs = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(lhs ^ rhs);
    }
    diff == 0
}

pub async fn require_api_token(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    let expected = state.config.api_token.as_bytes();
    if expected.is_empty() {
        return Err(AppError::Unauthorized(
            "server API token is not configured".to_string(),
        ));
    }

    let provided = extract_token(&req)
        .ok_or_else(|| AppError::Unauthorized("missing API token".to_string()))?;

    if provided.is_empty() || !constant_time_eq(provided.as_bytes(), expected) {
        return Err(AppError::Unauthorized("invalid API token".to_string()));
    }

    Ok(next.run(req).await)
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
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, header::RANGE])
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

    is_loopback_origin(origin, "http://127.0.0.1")
        || is_loopback_origin(origin, "http://localhost")
        || is_extension_origin(origin, "chrome-extension://")
        || is_extension_origin(origin, "moz-extension://")
        || configured_origins
            .iter()
            .any(|allowed| origin.eq_ignore_ascii_case(allowed))
}

fn is_loopback_origin(origin: &str, prefix: &str) -> bool {
    match origin.strip_prefix(prefix) {
        Some("") => true,
        Some(rest) => rest
            .strip_prefix(':')
            .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    }
}

fn is_extension_origin(origin: &str, prefix: &str) -> bool {
    origin
        .strip_prefix(prefix)
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
}

fn extract_token(req: &Request) -> Option<String> {
    if let Some(auth_value) = req.headers().get(header::AUTHORIZATION) {
        let auth_str = auth_value.to_str().ok()?;
        let (scheme, token) = auth_str.split_once(' ')?;
        if scheme.eq_ignore_ascii_case("bearer") {
            return Some(token.trim().to_string());
        }
        return None;
    }

    let query = req.uri().query()?;
    for pair in query.split('&') {
        if let Some(value) = pair.strip_prefix("token=") {
            return Some(percent_decode(value));
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
