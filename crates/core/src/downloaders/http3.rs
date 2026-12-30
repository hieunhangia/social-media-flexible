use std::collections::HashMap;
use std::future::poll_fn;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::{Buf, Bytes};
use http::header::{CONTENT_LENGTH, HeaderMap};
use http::{Request, StatusCode};
use quinn::congestion::BbrConfig;
use quinn::{ClientConfig, Endpoint, IdleTimeout, TransportConfig, VarInt};
use rustls::RootCertStore;
use tokio::task::JoinHandle;

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;
use crate::downloaders::dns::CachedMultiIpResolver;
use crate::downloaders::transport::parse_retry_after;

pub const H3_SHARD_COUNT: usize = 2;
pub const H3_CONNECT_TIMEOUT: Duration = Duration::from_millis(2500);
pub const H3_STREAM_WINDOW: u32 = 4 * 1024 * 1024;
pub const H3_CONN_WINDOW: u32 = 16 * 1024 * 1024;
pub const H3_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(15);
pub const H3_MAX_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

const DEFAULT_ALT_SVC_MAX_AGE: Duration = Duration::from_secs(3600);
const MAX_ALT_SVC_MAX_AGE: Duration = Duration::from_secs(86_400);
const MAX_PREALLOC_BODY_BYTES: u64 = 16 * 1024 * 1024;
const MAX_H3_CONNECT_ADDRS: usize = 2;
const H3_PER_ADDR_TIMEOUT: Duration = Duration::from_millis(1500);
const MAX_H3_POOL_SLOTS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AltSvcDirective {
    Advertise { port: u16, max_age: Duration },
    Clear,
}

/// Parses RFC 7838 `Alt-Svc` response headers for same-origin standard HTTP/3 (`h3`).
/// Third-party alt authorities (e.g. `h3="other.example:443"`) are ignored for TLS/SNI safety.
pub fn parse_alt_svc_h3(headers: &HeaderMap) -> Option<AltSvcDirective> {
    let mut best: Option<AltSvcDirective> = None;

    for value in headers.get_all(http::header::ALT_SVC) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("clear") {
            return Some(AltSvcDirective::Clear);
        }

        for entry in trimmed.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let mut parts = entry.split(';');
            let Some(main) = parts.next().map(str::trim) else {
                continue;
            };
            let Some((proto, authority_raw)) = main.split_once('=') else {
                continue;
            };
            if proto.trim() != "h3" {
                continue;
            }

            let authority = authority_raw.trim().trim_matches('"');
            let Some(port_str) = authority.strip_prefix(':') else {
                // Reject non-empty alternate hosts to preserve strict same-origin SNI/cert pinning.
                continue;
            };
            let Ok(port) = port_str.parse::<u16>() else {
                continue;
            };
            if port == 0 {
                continue;
            }

            let mut max_age = DEFAULT_ALT_SVC_MAX_AGE;
            let mut cleared = false;
            for param in parts {
                let param = param.trim();
                let Some((k, v)) = param.split_once('=') else {
                    continue;
                };
                if k.trim().eq_ignore_ascii_case("ma")
                    && let Ok(secs) = v.trim().trim_matches('"').parse::<u64>()
                {
                    if secs == 0 {
                        cleared = true;
                    } else {
                        max_age = Duration::from_secs(secs).min(MAX_ALT_SVC_MAX_AGE);
                    }
                }
            }

            if cleared {
                return Some(AltSvcDirective::Clear);
            }
            best = Some(AltSvcDirective::Advertise { port, max_age });
            break;
        }
    }

    best
}

pub enum H3FetchOutcome {
    Body {
        bytes: Vec<u8>,
        headers: HeaderMap,
    },
    RetryableStatus {
        status: StatusCode,
        retry_after: Option<Duration>,
    },
    FatalStatus {
        status: StatusCode,
    },
    FallbackToTcp(String),
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone)]
struct PooledH3Conn {
    id: u64,
    send_req: h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
    driver_alive: Arc<AtomicBool>,
    _driver_guard: Arc<AbortOnDrop>,
}

impl PooledH3Conn {
    fn is_alive(&self) -> bool {
        self.driver_alive.load(Ordering::Relaxed)
    }
}

type PoolKey = (String, u16, usize);
type PoolSlot = Arc<tokio::sync::Mutex<Option<PooledH3Conn>>>;

struct Endpoints {
    v4: Option<Endpoint>,
    v6: Option<Endpoint>,
}

struct Http3PoolInner {
    dns: Arc<CachedMultiIpResolver>,
    client_cfg: ClientConfig,
    endpoints: std::sync::OnceLock<Result<Endpoints, String>>,
    slots: Mutex<HashMap<PoolKey, PoolSlot>>,
    next_conn_id: AtomicU64,
}

#[derive(Clone)]
pub struct Http3Pool {
    inner: Arc<Http3PoolInner>,
}

impl Http3Pool {
    pub fn new(dns: Arc<CachedMultiIpResolver>) -> Result<Self, AppError> {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Self::with_root_store(dns, roots)
    }

    pub(crate) fn with_root_store(
        dns: Arc<CachedMultiIpResolver>,
        roots: RootCertStore,
    ) -> Result<Self, AppError> {
        let client_cfg = build_quic_client_config(roots)?;

        Ok(Self {
            inner: Arc::new(Http3PoolInner {
                dns,
                client_cfg,
                endpoints: std::sync::OnceLock::new(),
                slots: Mutex::new(HashMap::new()),
                next_conn_id: AtomicU64::new(1),
            }),
        })
    }

    fn get_endpoints(&self) -> Result<&Endpoints, &str> {
        // Lazily bind UDP endpoints inside an active Tokio runtime so TransportPool::new()
        // stays safe to construct synchronously (e.g., before entering the runtime or in tests).
        let res = self.inner.endpoints.get_or_init(|| {
            let v4 = bind_client_endpoint("0.0.0.0:0", self.inner.client_cfg.clone());
            let v6 = bind_client_endpoint("[::]:0", self.inner.client_cfg.clone());
            if v4.is_none() && v6.is_none() {
                Err("failed to bind any UDP socket for HTTP/3 client".into())
            } else {
                Ok(Endpoints { v4, v6 })
            }
        });
        res.as_ref().map_err(String::as_str)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_get(
        &self,
        url: &str,
        h3_port: u16,
        headers: &HeaderMap,
        shard_hint: usize,
        expected_byte_range: Option<u64>,
        read_timeout: Duration,
        body_max_duration: Duration,
        cancel: &CancelToken,
        live_bytes: Option<&AtomicU64>,
    ) -> Result<H3FetchOutcome, AppError> {
        let parsed = match reqwest::Url::parse(url) {
            Ok(u) if u.scheme() == "https" => u,
            _ => return Ok(H3FetchOutcome::FallbackToTcp("non-https URL".into())),
        };
        let Some(raw_host) = parsed.host_str() else {
            return Ok(H3FetchOutcome::FallbackToTcp("missing URL host".into()));
        };
        let host = raw_host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(raw_host)
            .to_ascii_lowercase();

        let authority = if h3_port == 443 {
            raw_host.to_owned()
        } else {
            format!("{raw_host}:{h3_port}")
        };
        let mut path_and_query = parsed.path().to_owned();
        if path_and_query.is_empty() {
            path_and_query.push('/');
        }
        if let Some(q) = parsed.query() {
            path_and_query.push('?');
            path_and_query.push_str(q);
        }
        let uri = format!("https://{authority}{path_and_query}");

        let mut req_builder = Request::builder().method("GET").uri(&uri);
        for (name, value) in headers {
            if is_forbidden_h3_header(name.as_str()) {
                continue;
            }
            req_builder = req_builder.header(name, value);
        }
        let req = match req_builder.body(()) {
            Ok(r) => r,
            Err(err) => {
                return Ok(H3FetchOutcome::FallbackToTcp(format!(
                    "invalid HTTP/3 request: {err}"
                )));
            }
        };

        let key: PoolKey = (host.clone(), h3_port, shard_hint % H3_SHARD_COUNT);
        let conn = match self.get_or_connect(&key, cancel).await? {
            Ok(c) => c,
            Err(reason) => return Ok(H3FetchOutcome::FallbackToTcp(reason)),
        };

        let mut send_req = conn.send_req.clone();
        let send_fut = async {
            let mut stream = send_req
                .send_request(req)
                .await
                .map_err(|e| format!("H3 send_request failed: {e}"))?;
            stream
                .finish()
                .await
                .map_err(|e| format!("H3 request finish failed: {e}"))?;
            let resp = stream
                .recv_response()
                .await
                .map_err(|e| format!("H3 recv_response failed: {e}"))?;
            Ok::<_, String>((stream, resp))
        };

        let (mut stream, resp) = match tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Canceled("manifest download canceled".into())),
            res = tokio::time::timeout(read_timeout, send_fut) => res,
        } {
            Ok(Ok(pair)) => pair,
            Ok(Err(err_msg)) => {
                self.evict_conn(&key, conn.id).await;
                return Ok(H3FetchOutcome::FallbackToTcp(err_msg));
            }
            Err(_) => {
                self.evict_conn(&key, conn.id).await;
                return Ok(H3FetchOutcome::FallbackToTcp(
                    "H3 response timed out".into(),
                ));
            }
        };

        let status = resp.status();
        let resp_headers = resp.headers().clone();

        if status.is_redirection() {
            return Ok(H3FetchOutcome::FallbackToTcp("redirect".into()));
        }
        if status == StatusCode::REQUEST_TIMEOUT
            || status == StatusCode::TOO_MANY_REQUESTS
            || status.is_server_error()
        {
            return Ok(H3FetchOutcome::RetryableStatus {
                status,
                retry_after: parse_retry_after(&resp_headers),
            });
        }
        if expected_byte_range.is_some() && status != StatusCode::PARTIAL_CONTENT {
            return Ok(H3FetchOutcome::FatalStatus { status });
        }
        if !status.is_success() {
            return Ok(H3FetchOutcome::FatalStatus { status });
        }

        let content_length = resp_headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        let expected_len = expected_byte_range.or(content_length);
        let initial_cap = expected_len.unwrap_or(0).min(MAX_PREALLOC_BODY_BYTES) as usize;
        let mut buf = Vec::with_capacity(initial_cap);
        let mut attempt_bytes = 0u64;
        let body_deadline = Instant::now() + body_max_duration;

        let body_err: Option<String> = loop {
            let now = Instant::now();
            if now >= body_deadline {
                break Some("H3 body exceeded max duration".into());
            }
            let chunk_timeout = read_timeout.min(body_deadline.saturating_duration_since(now));
            let chunk_res = tokio::select! {
                _ = cancel.cancelled() => {
                    if let Some(counter) = live_bytes {
                        subtract_atomic(counter, attempt_bytes);
                    }
                    return Err(AppError::Canceled("manifest download canceled".into()));
                }
                res = tokio::time::timeout(chunk_timeout, stream.recv_data()) => res,
            };

            match chunk_res {
                Ok(Ok(Some(mut chunk))) => {
                    while chunk.has_remaining() {
                        let slice = chunk.chunk();
                        let len = slice.len() as u64;
                        buf.extend_from_slice(slice);
                        attempt_bytes = attempt_bytes.saturating_add(len);
                        if let Some(counter) = live_bytes {
                            counter.fetch_add(len, Ordering::Relaxed);
                        }
                        chunk.advance(slice.len());
                    }
                }
                Ok(Ok(None)) => {
                    if let Some(expected) = expected_len
                        && attempt_bytes != expected
                    {
                        break Some(format!(
                            "H3 body truncated: expected {expected} bytes, got {attempt_bytes}"
                        ));
                    }
                    break None;
                }
                Ok(Err(err)) => break Some(format!("H3 recv_data failed: {err}")),
                Err(_) => break Some("H3 body timed out".into()),
            }
        };

        if let Some(err_msg) = body_err {
            if let Some(counter) = live_bytes {
                subtract_atomic(counter, attempt_bytes);
            }
            self.evict_conn(&key, conn.id).await;
            return Ok(H3FetchOutcome::FallbackToTcp(err_msg));
        }

        Ok(H3FetchOutcome::Body {
            bytes: buf,
            headers: resp_headers,
        })
    }

    async fn get_or_connect(
        &self,
        key: &PoolKey,
        cancel: &CancelToken,
    ) -> Result<Result<PooledH3Conn, String>, AppError> {
        let slot = self.get_or_insert_slot(key);
        let mut guard = tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Canceled("manifest download canceled".into())),
            g = slot.lock() => g,
        };

        if let Some(existing) = guard.as_ref() {
            if existing.is_alive() {
                return Ok(Ok(existing.clone()));
            }
            *guard = None;
        }

        let (host, port, _shard) = key;
        let addrs = match tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Canceled("manifest download canceled".into())),
            res = self.inner.dns.resolve_addrs(host, *port) => res,
        } {
            Ok(a) if !a.is_empty() => a,
            Ok(_) => return Ok(Err(format!("DNS returned no addresses for '{host}'"))),
            Err(err) => return Ok(Err(format!("DNS resolution failed for '{host}': {err}"))),
        };

        // Bound total connect budget across candidate IPs so a UDP-firewalled host fails over fast.
        let connect_deadline = Instant::now() + H3_CONNECT_TIMEOUT;
        let mut last_err = String::from("no matching UDP endpoint for resolved address");
        for addr in addrs.into_iter().take(MAX_H3_CONNECT_ADDRS) {
            let remaining = connect_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                last_err = format!("QUIC connect budget exhausted ({H3_CONNECT_TIMEOUT:?})");
                break;
            }
            let per_addr_timeout = remaining.min(H3_PER_ADDR_TIMEOUT);
            let Some(endpoint) = self.endpoint_for(addr) else {
                continue;
            };
            let connecting = match endpoint.connect(addr, host) {
                Ok(c) => c,
                Err(err) => {
                    last_err = format!("QUIC connect setup failed: {err}");
                    continue;
                }
            };
            let quic_conn = match tokio::select! {
                _ = cancel.cancelled() => return Err(AppError::Canceled("manifest download canceled".into())),
                res = tokio::time::timeout(per_addr_timeout, connecting) => res,
            } {
                Ok(Ok(c)) => c,
                Ok(Err(err)) => {
                    last_err = format!("QUIC handshake failed ({addr}): {err}");
                    continue;
                }
                Err(_) => {
                    last_err = format!("QUIC handshake timed out ({addr})");
                    continue;
                }
            };

            let init_remaining = connect_deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(500));
            let (mut driver, send_req) = match tokio::select! {
                _ = cancel.cancelled() => return Err(AppError::Canceled("manifest download canceled".into())),
                res = tokio::time::timeout(init_remaining, h3::client::new(h3_quinn::Connection::new(quic_conn))) => res,
            } {
                Ok(Ok(pair)) => pair,
                Ok(Err(err)) => {
                    last_err = format!("HTTP/3 init failed ({addr}): {err}");
                    continue;
                }
                Err(_) => {
                    last_err = format!("HTTP/3 init timed out ({addr})");
                    continue;
                }
            };

            let driver_alive = Arc::new(AtomicBool::new(true));
            let alive_flag = Arc::clone(&driver_alive);
            let driver_task = tokio::spawn(async move {
                let _ = poll_fn(|cx| driver.poll_close(cx)).await;
                alive_flag.store(false, Ordering::Relaxed);
            });

            let conn = PooledH3Conn {
                id: self.inner.next_conn_id.fetch_add(1, Ordering::Relaxed),
                send_req,
                driver_alive,
                _driver_guard: Arc::new(AbortOnDrop(driver_task)),
            };
            *guard = Some(conn.clone());
            return Ok(Ok(conn));
        }

        Ok(Err(last_err))
    }

    async fn evict_conn(&self, key: &PoolKey, conn_id: u64) {
        let slot = {
            let guard = self.inner.slots.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(key).cloned()
        };
        if let Some(slot) = slot {
            let mut guard = slot.lock().await;
            if guard.as_ref().is_some_and(|c| c.id == conn_id) {
                *guard = None;
            }
        }
    }

    fn get_or_insert_slot(&self, key: &PoolKey) -> PoolSlot {
        let mut guard = self.inner.slots.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_H3_POOL_SLOTS && !guard.contains_key(key) {
            guard.retain(|_, slot| {
                Arc::strong_count(slot) > 1
                    || slot
                        .try_lock()
                        .is_ok_and(|g| g.as_ref().is_some_and(PooledH3Conn::is_alive))
            });
            if guard.len() >= MAX_H3_POOL_SLOTS
                && let Some(evict_key) = guard
                    .iter()
                    .find(|(_, slot)| Arc::strong_count(slot) == 1)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&evict_key);
            }
        }
        Arc::clone(
            guard
                .entry(key.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None))),
        )
    }

    fn endpoint_for(&self, addr: SocketAddr) -> Option<&Endpoint> {
        let eps = self.get_endpoints().ok()?;
        match addr {
            SocketAddr::V4(_) => eps.v4.as_ref(),
            SocketAddr::V6(_) => eps.v6.as_ref(),
        }
    }
}

#[allow(deprecated)] // rustls 0.23.48 deprecated ring::default_provider only for lacking PQ; ring is our locked provider.
pub(crate) fn ring_crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn build_quic_client_config(roots: RootCertStore) -> Result<ClientConfig, AppError> {
    let mut tls = rustls::ClientConfig::builder_with_provider(ring_crypto_provider())
    .with_protocol_versions(&[&rustls::version::TLS13])
    .map_err(|err| AppError::Internal(format!("HTTP/3 TLS 1.3 config failed: {err}")))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    tls.alpn_protocols = vec![b"h3".to_vec()];

    let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .map_err(|err| AppError::Internal(format!("HTTP/3 QUIC crypto config failed: {err}")))?;

    let mut transport_cfg = TransportConfig::default();
    transport_cfg.congestion_controller_factory(Arc::new(BbrConfig::default()));
    transport_cfg.receive_window(VarInt::from_u32(H3_CONN_WINDOW));
    transport_cfg.stream_receive_window(VarInt::from_u32(H3_STREAM_WINDOW));
    transport_cfg.keep_alive_interval(Some(H3_KEEP_ALIVE_INTERVAL));
    let idle = IdleTimeout::try_from(H3_MAX_IDLE_TIMEOUT)
        .map_err(|err| AppError::Internal(format!("invalid QUIC idle timeout: {err}")))?;
    transport_cfg.max_idle_timeout(Some(idle));

    let mut client_cfg = ClientConfig::new(Arc::new(quic_crypto));
    client_cfg.transport_config(Arc::new(transport_cfg));
    Ok(client_cfg)
}

fn bind_client_endpoint(bind: &str, client_cfg: ClientConfig) -> Option<Endpoint> {
    let addr: SocketAddr = bind.parse().ok()?;
    let mut endpoint = match Endpoint::client(addr) {
        Ok(ep) => ep,
        Err(err) => {
            tracing::debug!(bind, %err, "failed to bind HTTP/3 UDP endpoint");
            return None;
        }
    };
    endpoint.set_default_client_config(client_cfg);
    Some(endpoint)
}

fn is_forbidden_h3_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "transfer-encoding"
            | "upgrade"
            | "proxy-connection"
            | "host"
    )
}

fn subtract_atomic(counter: &AtomicU64, amount: u64) {
    if amount == 0 {
        return;
    }
    let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
        Some(cur.saturating_sub(amount))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::atomic::AtomicUsize;

    use http::header::{ALT_SVC, HeaderValue, RANGE, RETRY_AFTER};
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

    use crate::core::cancel::cancel_pair;
    use crate::downloaders::transport::{TransportConfig, TransportPool};

    // Test CA (basicConstraints=CA:TRUE) signing an end-entity leaf valid for DNS:localhost and IP:127.0.0.1.
    const TEST_CA_DER: &[u8] = &[
        48, 130, 1, 114, 48, 130, 1, 24, 160, 3, 2, 1, 2, 2, 20, 58, 196, 175, 122, 102, 231, 30,
        102, 1, 117, 237, 122, 46, 205, 227, 239, 100, 188, 172, 5, 48, 10, 6, 8, 42, 134, 72,
        206, 61, 4, 3, 2, 48, 22, 49, 20, 48, 18, 6, 3, 85, 4, 3, 12, 11, 115, 109, 102, 45, 116,
        101, 115, 116, 45, 99, 97, 48, 32, 23, 13, 50, 54, 49, 50, 51, 48, 49, 55, 48, 49, 50, 54,
        90, 24, 15, 50, 49, 50, 54, 49, 50, 48, 54, 49, 55, 48, 49, 50, 54, 90, 48, 22, 49, 20,
        48, 18, 6, 3, 85, 4, 3, 12, 11, 115, 109, 102, 45, 116, 101, 115, 116, 45, 99, 97, 48, 89,
        48, 19, 6, 7, 42, 134, 72, 206, 61, 2, 1, 6, 8, 42, 134, 72, 206, 61, 3, 1, 7, 3, 66, 0,
        4, 163, 175, 205, 211, 230, 62, 251, 198, 76, 86, 115, 93, 232, 16, 11, 57, 157, 227, 13,
        39, 247, 131, 102, 39, 144, 54, 233, 148, 66, 113, 104, 187, 177, 244, 119, 54, 103, 135,
        173, 23, 158, 10, 129, 49, 134, 31, 232, 232, 28, 135, 104, 57, 180, 100, 116, 38, 145,
        63, 26, 190, 10, 164, 217, 64, 163, 66, 48, 64, 48, 29, 6, 3, 85, 29, 14, 4, 22, 4, 20,
        14, 76, 141, 218, 237, 192, 44, 59, 204, 219, 124, 203, 243, 178, 182, 104, 249, 123, 31,
        140, 48, 15, 6, 3, 85, 29, 19, 1, 1, 255, 4, 5, 48, 3, 1, 1, 255, 48, 14, 6, 3, 85, 29,
        15, 1, 1, 255, 4, 4, 3, 2, 1, 6, 48, 10, 6, 8, 42, 134, 72, 206, 61, 4, 3, 2, 3, 72, 0,
        48, 69, 2, 32, 39, 3, 39, 229, 127, 225, 180, 127, 33, 93, 14, 66, 2, 132, 16, 221, 179,
        112, 225, 26, 231, 151, 229, 126, 51, 122, 67, 84, 203, 239, 216, 0, 2, 33, 0, 207, 144,
        98, 170, 41, 114, 151, 10, 18, 163, 123, 53, 155, 218, 199, 162, 33, 255, 42, 173, 32, 22,
        20, 202, 247, 247, 91, 35, 13, 135, 62, 197,
    ];
    const TEST_CERT_DER: &[u8] = &[
        48, 130, 1, 128, 48, 130, 1, 37, 160, 3, 2, 1, 2, 2, 20, 87, 243, 94, 96, 156, 118, 165,
        95, 30, 19, 179, 218, 166, 255, 105, 14, 208, 235, 133, 72, 48, 10, 6, 8, 42, 134, 72,
        206, 61, 4, 3, 2, 48, 22, 49, 20, 48, 18, 6, 3, 85, 4, 3, 12, 11, 115, 109, 102, 45, 116,
        101, 115, 116, 45, 99, 97, 48, 32, 23, 13, 50, 54, 49, 50, 51, 48, 49, 55, 48, 49, 50, 54,
        90, 24, 15, 50, 49, 50, 54, 49, 50, 48, 54, 49, 55, 48, 49, 50, 54, 90, 48, 20, 49, 18,
        48, 16, 6, 3, 85, 4, 3, 12, 9, 108, 111, 99, 97, 108, 104, 111, 115, 116, 48, 89, 48, 19,
        6, 7, 42, 134, 72, 206, 61, 2, 1, 6, 8, 42, 134, 72, 206, 61, 3, 1, 7, 3, 66, 0, 4, 202,
        188, 154, 219, 95, 152, 163, 134, 161, 124, 146, 107, 4, 150, 203, 204, 81, 24, 241, 137,
        21, 26, 190, 203, 120, 246, 33, 227, 254, 46, 57, 62, 2, 40, 1, 37, 22, 42, 151, 147, 25,
        1, 169, 85, 166, 45, 77, 161, 219, 15, 37, 229, 7, 80, 127, 5, 33, 147, 107, 110, 130,
        113, 22, 62, 163, 81, 48, 79, 48, 12, 6, 3, 85, 29, 19, 1, 1, 255, 4, 2, 48, 0, 48, 14, 6,
        3, 85, 29, 15, 1, 1, 255, 4, 4, 3, 2, 7, 128, 48, 19, 6, 3, 85, 29, 37, 4, 12, 48, 10, 6,
        8, 43, 6, 1, 5, 5, 7, 3, 1, 48, 26, 6, 3, 85, 29, 17, 4, 19, 48, 17, 130, 9, 108, 111, 99,
        97, 108, 104, 111, 115, 116, 135, 4, 127, 0, 0, 1, 48, 10, 6, 8, 42, 134, 72, 206, 61, 4,
        3, 2, 3, 73, 0, 48, 70, 2, 33, 0, 227, 209, 253, 37, 86, 197, 176, 164, 54, 134, 158, 106,
        31, 183, 11, 88, 59, 130, 230, 172, 59, 24, 161, 201, 166, 93, 230, 170, 187, 86, 181,
        250, 2, 33, 0, 199, 130, 211, 120, 248, 248, 55, 31, 116, 211, 89, 45, 231, 101, 137, 203,
        1, 97, 106, 113, 207, 168, 60, 243, 222, 105, 47, 122, 67, 90, 164, 152,
    ];
    const TEST_KEY_DER: &[u8] = &[
        48, 129, 135, 2, 1, 0, 48, 19, 6, 7, 42, 134, 72, 206, 61, 2, 1, 6, 8, 42, 134, 72, 206,
        61, 3, 1, 7, 4, 109, 48, 107, 2, 1, 1, 4, 32, 246, 61, 213, 115, 212, 174, 60, 206, 52,
        131, 176, 136, 137, 110, 58, 111, 174, 52, 121, 49, 31, 158, 68, 62, 249, 6, 108, 242,
        103, 193, 89, 14, 161, 68, 3, 66, 0, 4, 202, 188, 154, 219, 95, 152, 163, 134, 161, 124,
        146, 107, 4, 150, 203, 204, 81, 24, 241, 137, 21, 26, 190, 203, 120, 246, 33, 227, 254,
        46, 57, 62, 2, 40, 1, 37, 22, 42, 151, 147, 25, 1, 169, 85, 166, 45, 77, 161, 219, 15, 37,
        229, 7, 80, 127, 5, 33, 147, 107, 110, 130, 113, 22, 62,
    ];

    fn headers_with_alt_svc(val: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(ALT_SVC, HeaderValue::from_str(val).expect("header"));
        h
    }

    #[test]
    fn parse_alt_svc_variants() {
        assert_eq!(
            parse_alt_svc_h3(&headers_with_alt_svc("h3=\":443\"; ma=86400")),
            Some(AltSvcDirective::Advertise {
                port: 443,
                max_age: Duration::from_secs(86_400),
            })
        );
        assert_eq!(
            parse_alt_svc_h3(&headers_with_alt_svc("h2=\":443\", h3=\":8443\"; ma=120")),
            Some(AltSvcDirective::Advertise {
                port: 8443,
                max_age: Duration::from_secs(120),
            })
        );
        assert_eq!(
            parse_alt_svc_h3(&headers_with_alt_svc("clear")),
            Some(AltSvcDirective::Clear)
        );
        assert_eq!(
            parse_alt_svc_h3(&headers_with_alt_svc("h3=\":443\"; ma=0")),
            Some(AltSvcDirective::Clear)
        );
        assert_eq!(
            parse_alt_svc_h3(&headers_with_alt_svc("h3=\"evil.com:443\"; ma=3600")),
            None
        );
        assert_eq!(
            parse_alt_svc_h3(&headers_with_alt_svc("h3-29=\":443\"; ma=3600")),
            None
        );
        assert_eq!(
            parse_alt_svc_h3(&headers_with_alt_svc("h3=\":0\"; ma=3600")),
            None
        );
        assert_eq!(parse_alt_svc_h3(&headers_with_alt_svc("garbage")), None);
    }

    #[test]
    fn host_telemetry_h3_discovery_and_failover() {
        let pool = TransportPool::new(TransportConfig::default()).expect("pool");
        assert_eq!(pool.h3_port_for("cdn.example.com"), None);

        pool.observe_alt_svc(
            "CDN.Example.COM",
            &headers_with_alt_svc("h3=\":8443\"; ma=600"),
        );
        assert_eq!(pool.h3_port_for("cdn.example.com"), Some(8443));

        // Single failure keeps H3 enabled; second failure blocks for TTL.
        pool.record_h3_failure("cdn.example.com");
        assert_eq!(pool.h3_port_for("cdn.example.com"), Some(8443));
        pool.record_h3_failure("cdn.example.com");
        assert_eq!(pool.h3_port_for("cdn.example.com"), None);

        // Success clears failure counter and blocklist.
        pool.record_h3_success("cdn.example.com");
        assert_eq!(pool.h3_port_for("cdn.example.com"), Some(8443));

        // Clear directive removes advertised port.
        pool.observe_alt_svc("cdn.example.com", &headers_with_alt_svc("clear"));
        assert_eq!(pool.h3_port_for("cdn.example.com"), None);
    }

    #[tokio::test]
    async fn real_loopback_quic_bbr_http3_fetch_and_byte_range() {
        let ca_cert = CertificateDer::from(TEST_CA_DER.to_vec());
        let cert = CertificateDer::from(TEST_CERT_DER.to_vec());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(TEST_KEY_DER.to_vec()));

        let mut server_tls = rustls::ServerConfig::builder_with_provider(ring_crypto_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("tls13")
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .expect("server cert");
        server_tls.alpn_protocols = vec![b"h3".to_vec()];

        let quic_server_crypto =
            quinn::crypto::rustls::QuicServerConfig::try_from(server_tls).expect("quic server");
        let server_cfg = quinn::ServerConfig::with_crypto(Arc::new(quic_server_crypto));
        let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("bind");
        let server_endpoint = Endpoint::server(server_cfg, bind_addr).expect("server endpoint");
        let port = server_endpoint.local_addr().expect("local addr").port();

        let payload: Arc<Vec<u8>> = Arc::new((0..4096usize).map(|i| (i % 251) as u8).collect());
        let hits = Arc::new(AtomicUsize::new(0));
        let payload_srv = Arc::clone(&payload);
        let hits_srv = Arc::clone(&hits);

        let server_task = tokio::spawn(async move {
            while let Some(incoming) = server_endpoint.accept().await {
                let payload_conn = Arc::clone(&payload_srv);
                let hits_conn = Arc::clone(&hits_srv);
                tokio::spawn(async move {
                    let Ok(quic_conn) = incoming.await else {
                        return;
                    };
                    let Ok(mut h3_conn) =
                        h3::server::Connection::<_, Bytes>::new(h3_quinn::Connection::new(quic_conn))
                            .await
                    else {
                        return;
                    };
                    while let Ok(Some(resolver)) = h3_conn.accept().await {
                        let payload_req = Arc::clone(&payload_conn);
                        let hits_req = Arc::clone(&hits_conn);
                        tokio::spawn(async move {
                            let Ok((req, mut stream)) = resolver.resolve_request().await else {
                                return;
                            };
                            hits_req.fetch_add(1, Ordering::SeqCst);
                            let path = req.uri().path();
                            if path == "/redirect" {
                                let resp = http::Response::builder()
                                    .status(StatusCode::FOUND)
                                    .header(http::header::LOCATION, "https://localhost/full")
                                    .body(())
                                    .expect("resp");
                                let _ = stream.send_response(resp).await;
                                let _ = stream.finish().await;
                                return;
                            }
                            if path == "/limit" {
                                let resp = http::Response::builder()
                                    .status(StatusCode::TOO_MANY_REQUESTS)
                                    .header(RETRY_AFTER, "7")
                                    .body(())
                                    .expect("resp");
                                let _ = stream.send_response(resp).await;
                                let _ = stream.finish().await;
                                return;
                            }
                            if let Some(range_val) =
                                req.headers().get(RANGE).and_then(|v| v.to_str().ok())
                                && let Some(spec) = range_val.strip_prefix("bytes=")
                                && let Some((s, e)) = spec.split_once('-')
                                && let (Ok(start), Ok(end)) =
                                    (s.parse::<usize>(), e.parse::<usize>())
                                && start <= end
                                && end < payload_req.len()
                            {
                                let slice = Bytes::copy_from_slice(&payload_req[start..=end]);
                                let resp = http::Response::builder()
                                    .status(StatusCode::PARTIAL_CONTENT)
                                    .header(CONTENT_LENGTH, slice.len().to_string())
                                    .header(ALT_SVC, format!("h3=\":{port}\"; ma=3600"))
                                    .body(())
                                    .expect("resp");
                                if stream.send_response(resp).await.is_ok() {
                                    let _ = stream.send_data(slice).await;
                                    let _ = stream.finish().await;
                                }
                                return;
                            }

                            let body = Bytes::copy_from_slice(&payload_req);
                            let resp = http::Response::builder()
                                .status(StatusCode::OK)
                                .header(CONTENT_LENGTH, body.len().to_string())
                                .header(ALT_SVC, format!("h3=\":{port}\"; ma=3600"))
                                .body(())
                                .expect("resp");
                            if stream.send_response(resp).await.is_ok() {
                                let _ = stream.send_data(body).await;
                                let _ = stream.finish().await;
                            }
                        });
                    }
                });
            }
        });

        let dns = Arc::new(CachedMultiIpResolver::with_lookup(
            Duration::from_secs(60),
            Arc::new(|_| Box::pin(async { Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]) })),
        ));
        let mut roots = RootCertStore::empty();
        roots.add(ca_cert).expect("add test ca");
        let h3_pool = Arc::new(Http3Pool::with_root_store(dns, roots).expect("h3 pool"));
        let (_handle, cancel) = cancel_pair();
        let live_bytes = AtomicU64::new(0);

        // 6 concurrent full + byte-range requests across both shards.
        let mut tasks = Vec::new();
        for idx in 0..6usize {
            let pool = Arc::clone(&h3_pool);
            let cancel = cancel.clone();
            let expected = Arc::clone(&payload);
            tasks.push(tokio::spawn(async move {
                let mut hdrs = HeaderMap::new();
                hdrs.insert(http::header::CONNECTION, HeaderValue::from_static("keep-alive"));
                let (range_len, slice_expected) = if idx % 2 == 0 {
                    (None, expected.as_slice())
                } else {
                    hdrs.insert(RANGE, HeaderValue::from_static("bytes=100-599"));
                    (Some(500u64), &expected[100..=599])
                };
                let outcome = pool
                    .fetch_get(
                        &format!("https://localhost:{port}/seg-{idx}"),
                        port,
                        &hdrs,
                        idx,
                        range_len,
                        Duration::from_secs(5),
                        Duration::from_secs(10),
                        &cancel,
                        None,
                    )
                    .await
                    .expect("fetch");
                match outcome {
                    H3FetchOutcome::Body { bytes, headers } => {
                        assert_eq!(bytes.as_slice(), slice_expected);
                        assert!(parse_alt_svc_h3(&headers).is_some());
                    }
                    H3FetchOutcome::FallbackToTcp(reason) => {
                        panic!("expected HTTP/3 body, got FallbackToTcp({reason})")
                    }
                    H3FetchOutcome::RetryableStatus { status, .. } => {
                        panic!("expected HTTP/3 body, got RetryableStatus({status})")
                    }
                    H3FetchOutcome::FatalStatus { status } => {
                        panic!("expected HTTP/3 body, got FatalStatus({status})")
                    }
                }
            }));
        }
        for t in tasks {
            t.await.expect("join");
        }

        // Verify live_bytes counter, 429 Retry-After, and 302 redirect fallback.
        let out = h3_pool
            .fetch_get(
                &format!("https://localhost:{port}/full"),
                port,
                &HeaderMap::new(),
                0,
                None,
                Duration::from_secs(5),
                Duration::from_secs(10),
                &cancel,
                Some(&live_bytes),
            )
            .await
            .expect("full");
        assert!(matches!(out, H3FetchOutcome::Body { .. }));
        assert_eq!(live_bytes.load(Ordering::Relaxed), payload.len() as u64);

        let limited = h3_pool
            .fetch_get(
                &format!("https://localhost:{port}/limit"),
                port,
                &HeaderMap::new(),
                0,
                None,
                Duration::from_secs(5),
                Duration::from_secs(10),
                &cancel,
                None,
            )
            .await
            .expect("limit");
        match limited {
            H3FetchOutcome::RetryableStatus {
                status,
                retry_after,
            } => {
                assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
                assert_eq!(retry_after, Some(Duration::from_secs(7)));
            }
            _ => panic!("expected retryable 429"),
        }

        let redir = h3_pool
            .fetch_get(
                &format!("https://localhost:{port}/redirect"),
                port,
                &HeaderMap::new(),
                1,
                None,
                Duration::from_secs(5),
                Duration::from_secs(10),
                &cancel,
                None,
            )
            .await
            .expect("redirect");
        assert!(matches!(redir, H3FetchOutcome::FallbackToTcp(ref r) if r == "redirect"));

        // Closed UDP port cleanly falls back to TCP without hanging.
        let unreachable_port = {
            let tmp = std::net::UdpSocket::bind("127.0.0.1:0").expect("tmp udp");
            tmp.local_addr().expect("addr").port()
        };
        let fallback = h3_pool
            .fetch_get(
                &format!("https://localhost:{unreachable_port}/fail"),
                unreachable_port,
                &HeaderMap::new(),
                0,
                None,
                Duration::from_millis(400),
                Duration::from_secs(1),
                &cancel,
                None,
            )
            .await
            .expect("fallback");
        assert!(matches!(fallback, H3FetchOutcome::FallbackToTcp(_)));
        assert!(hits.load(Ordering::SeqCst) >= 9);

        server_task.abort();
    }
}
