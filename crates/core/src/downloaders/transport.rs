use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::header::{HeaderMap, RETRY_AFTER};

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;
use crate::downloaders::dns::{CachedMultiIpResolver, DEFAULT_DNS_CACHE_TTL};
use crate::downloaders::http3::{AltSvcDirective, Http3Pool, parse_alt_svc_h3};

pub const HTTP_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
pub const HTTP_TCP_KEEPALIVE: Duration = Duration::from_secs(30);
pub const HTTP2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(15);
pub const HTTP2_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);
pub const H2_STREAM_WINDOW: u32 = 4 * 1024 * 1024;
pub const H2_CONN_WINDOW: u32 = 16 * 1024 * 1024;
pub const H2_SHARD_COUNT: usize = 4;
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

const H2_DEMOTION_THRESHOLD: u32 = 2;
const H2_DEMOTION_TTL: Duration = Duration::from_secs(600);
const H3_FAILURE_THRESHOLD: u32 = 2;
const H3_BLOCK_TTL: Duration = Duration::from_secs(600);
const MAX_HOST_TELEMETRY_ENTRIES: usize = 512;
const MAX_BACKOFF: Duration = Duration::from_secs(8);

#[derive(Debug, Clone)]
pub struct TransportConfig {
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub bulk_pool_max_idle: usize,
    pub proxy: Option<String>,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(15),
            read_timeout: Duration::from_secs(30),
            bulk_pool_max_idle: 32,
            proxy: None,
        }
    }
}

pub fn is_http_proxy_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

#[derive(Debug, Default)]
struct HostStats {
    h2_failures: u32,
    h2_demoted_until: Option<Instant>,
    h3_port: Option<u16>,
    h3_expires_at: Option<Instant>,
    h3_failures: u32,
    h3_blocked_until: Option<Instant>,
    needs_impersonate: bool,
}

struct TransportPoolInner {
    http3: Option<Arc<Http3Pool>>,
    bulk_http1: reqwest::Client,
    h2_shards: Vec<reqwest::Client>,
    retry_http1: reqwest::Client,
    host_telemetry: RwLock<HashMap<String, HostStats>>,
    has_proxy: bool,
}

#[derive(Clone)]
pub struct TransportPool {
    inner: Arc<TransportPoolInner>,
}

impl TransportPool {
    pub fn new(config: TransportConfig) -> Result<Self, AppError> {
        let proxy = match config
            .proxy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                if !is_http_proxy_url(raw) {
                    return Err(AppError::BadRequest(format!(
                        "unsupported proxy scheme for TransportPool (expected http:// or https://): {raw}"
                    )));
                }
                Some(reqwest::Proxy::all(raw).map_err(|err| {
                    AppError::BadRequest(format!("invalid HTTP proxy URL: {err}"))
                })?)
            }
            None => None,
        };
        let has_proxy = proxy.is_some();

        let dns_resolver = Arc::new(CachedMultiIpResolver::new(DEFAULT_DNS_CACHE_TTL));
        let bulk_idle = config.bulk_pool_max_idle.max(32);
        let bulk_http1 = build_http1_client(
            config.connect_timeout,
            config.read_timeout,
            bulk_idle,
            Arc::clone(&dns_resolver),
            proxy.clone(),
            "bulk HTTP/1.1",
        )?;
        let retry_http1 = build_http1_client(
            config.connect_timeout,
            config.read_timeout,
            bulk_idle,
            Arc::clone(&dns_resolver),
            proxy.clone(),
            "retry HTTP/1.1",
        )?;

        let mut h2_shards = Vec::with_capacity(H2_SHARD_COUNT);
        for idx in 0..H2_SHARD_COUNT {
            // Do NOT enable http2_adaptive_window(true) here: in reqwest/hyper it
            // explicitly overrides initial stream/connection window sizes and starts
            // probing from 64 KiB. Static 4 MiB / 16 MiB windows saturate BDP on RTT #1.
            let mut builder = reqwest::Client::builder()
                .dns_resolver(Arc::clone(&dns_resolver))
                .connect_timeout(config.connect_timeout)
                .read_timeout(config.read_timeout)
                .tcp_nodelay(true)
                .tcp_keepalive(HTTP_TCP_KEEPALIVE)
                .pool_idle_timeout(HTTP_POOL_IDLE_TIMEOUT)
                .pool_max_idle_per_host(8)
                .http2_initial_stream_window_size(Some(H2_STREAM_WINDOW))
                .http2_initial_connection_window_size(Some(H2_CONN_WINDOW))
                .http2_keep_alive_interval(HTTP2_KEEP_ALIVE_INTERVAL)
                .http2_keep_alive_timeout(HTTP2_KEEP_ALIVE_TIMEOUT)
                .redirect(reqwest::redirect::Policy::limited(10));
            if let Some(ref p) = proxy {
                builder = builder.proxy(p.clone());
            }
            let client = builder.build().map_err(|err| {
                AppError::Internal(format!("failed to build HTTP/2 shard #{idx} client: {err}"))
            })?;
            h2_shards.push(client);
        }

        // Disable direct UDP HTTP/3 when proxied so traffic never bypasses the HTTP proxy.
        let http3 = if has_proxy {
            None
        } else {
            match Http3Pool::new(Arc::clone(&dns_resolver)) {
                Ok(pool) => Some(Arc::new(pool)),
                Err(err) => {
                    tracing::debug!(%err, "HTTP/3 UDP pool disabled; falling back to TCP/H2");
                    None
                }
            }
        };

        Ok(Self {
            inner: Arc::new(TransportPoolInner {
                http3,
                bulk_http1,
                h2_shards,
                retry_http1,
                host_telemetry: RwLock::new(HashMap::new()),
                has_proxy,
            }),
        })
    }

    pub fn has_proxy(&self) -> bool {
        self.inner.has_proxy
    }

    pub fn http3_pool(&self) -> Option<&Arc<Http3Pool>> {
        self.inner.http3.as_ref()
    }

    pub fn bulk_client(&self) -> &reqwest::Client {
        &self.inner.bulk_http1
    }

    pub fn manifest_client_for(&self, host: &str, shard_hint: usize) -> &reqwest::Client {
        if self.is_h2_demoted(host) {
            return &self.inner.bulk_http1;
        }
        let idx = shard_hint % self.inner.h2_shards.len();
        &self.inner.h2_shards[idx]
    }

    pub fn retry_client(&self) -> &reqwest::Client {
        &self.inner.retry_http1
    }

    pub fn shard_count(&self) -> usize {
        self.inner.h2_shards.len()
    }

    pub fn is_h2_demoted(&self, host: &str) -> bool {
        let key = normalize_host(host);
        let guard = self
            .inner
            .host_telemetry
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let Some(stats) = guard.get(&key) else {
            return false;
        };
        stats
            .h2_demoted_until
            .is_some_and(|until| Instant::now() < until)
    }

    pub fn record_h2_failure(&self, host: &str) {
        let key = normalize_host(host);
        let mut guard = self
            .inner
            .host_telemetry
            .write()
            .unwrap_or_else(|e| e.into_inner());
        prune_telemetry_if_needed(&mut guard, &key);
        let stats = guard.entry(key).or_default();
        stats.h2_failures = stats.h2_failures.saturating_add(1);
        if stats.h2_failures >= H2_DEMOTION_THRESHOLD {
            stats.h2_demoted_until = Some(Instant::now() + H2_DEMOTION_TTL);
        }
    }

    pub fn record_h2_success(&self, host: &str) {
        let key = normalize_host(host);
        let mut guard = self
            .inner
            .host_telemetry
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(stats) = guard.get_mut(&key) {
            stats.h2_failures = 0;
            stats.h2_demoted_until = None;
        }
    }

    pub fn observe_alt_svc(&self, host: &str, headers: &HeaderMap) {
        let Some(directive) = parse_alt_svc_h3(headers) else {
            return;
        };
        let key = normalize_host(host);
        let mut guard = self
            .inner
            .host_telemetry
            .write()
            .unwrap_or_else(|e| e.into_inner());
        prune_telemetry_if_needed(&mut guard, &key);
        let stats = guard.entry(key).or_default();
        match directive {
            AltSvcDirective::Advertise { port, max_age } => {
                stats.h3_port = Some(port);
                stats.h3_expires_at = Some(Instant::now() + max_age);
            }
            AltSvcDirective::Clear => {
                stats.h3_port = None;
                stats.h3_expires_at = None;
            }
        }
    }

    pub fn h3_port_for(&self, host: &str) -> Option<u16> {
        self.inner.http3.as_ref()?;
        let key = normalize_host(host);
        let guard = self
            .inner
            .host_telemetry
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let stats = guard.get(&key)?;
        let now = Instant::now();
        if stats.h3_blocked_until.is_some_and(|until| now < until) {
            return None;
        }
        let port = stats.h3_port?;
        stats
            .h3_expires_at
            .is_some_and(|exp| now < exp)
            .then_some(port)
    }

    pub fn record_h3_failure(&self, host: &str) {
        let key = normalize_host(host);
        let mut guard = self
            .inner
            .host_telemetry
            .write()
            .unwrap_or_else(|e| e.into_inner());
        prune_telemetry_if_needed(&mut guard, &key);
        let stats = guard.entry(key).or_default();
        stats.h3_failures = stats.h3_failures.saturating_add(1);
        if stats.h3_failures >= H3_FAILURE_THRESHOLD {
            stats.h3_blocked_until = Some(Instant::now() + H3_BLOCK_TTL);
        }
    }

    pub fn record_h3_success(&self, host: &str) {
        let key = normalize_host(host);
        let mut guard = self
            .inner
            .host_telemetry
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(stats) = guard.get_mut(&key) {
            stats.h3_failures = 0;
            stats.h3_blocked_until = None;
        }
    }

    pub fn host_needs_impersonate(&self, host: &str) -> bool {
        let key = normalize_host(host);
        let guard = self
            .inner
            .host_telemetry
            .read()
            .unwrap_or_else(|e| e.into_inner());
        guard.get(&key).is_some_and(|s| s.needs_impersonate)
    }

    pub fn mark_host_needs_impersonate(&self, host: &str) {
        let key = normalize_host(host);
        let mut guard = self
            .inner
            .host_telemetry
            .write()
            .unwrap_or_else(|e| e.into_inner());
        prune_telemetry_if_needed(&mut guard, &key);
        guard.entry(key).or_default().needs_impersonate = true;
    }
}

fn prune_telemetry_if_needed(map: &mut HashMap<String, HostStats>, keep_key: &str) {
    if map.len() < MAX_HOST_TELEMETRY_ENTRIES || map.contains_key(keep_key) {
        return;
    }
    let now = Instant::now();
    map.retain(|_, s| {
        s.needs_impersonate
            || s.h2_demoted_until.is_some_and(|u| now < u)
            || s.h3_blocked_until.is_some_and(|u| now < u)
            || s.h3_expires_at.is_some_and(|u| now < u)
    });
    if map.len() >= MAX_HOST_TELEMETRY_ENTRIES
        && let Some(evict_key) = map.keys().find(|k| k.as_str() != keep_key).cloned()
    {
        map.remove(&evict_key);
    }
}

fn build_http1_client(
    connect_timeout: Duration,
    read_timeout: Duration,
    pool_max_idle_per_host: usize,
    dns_resolver: Arc<CachedMultiIpResolver>,
    proxy: Option<reqwest::Proxy>,
    label: &str,
) -> Result<reqwest::Client, AppError> {
    let mut builder = reqwest::Client::builder()
        .dns_resolver(dns_resolver)
        .http1_only()
        .connect_timeout(connect_timeout)
        .read_timeout(read_timeout)
        .tcp_nodelay(true)
        .tcp_keepalive(HTTP_TCP_KEEPALIVE)
        .pool_idle_timeout(HTTP_POOL_IDLE_TIMEOUT)
        .pool_max_idle_per_host(pool_max_idle_per_host)
        .redirect(reqwest::redirect::Policy::limited(10));
    if let Some(p) = proxy {
        builder = builder.proxy(p);
    }
    builder
        .build()
        .map_err(|err| AppError::Internal(format!("failed to build {label} client: {err}")))
}

fn normalize_host(host: &str) -> String {
    host.trim().to_ascii_lowercase()
}

pub fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    parse_retry_after_at(headers, SystemTime::now())
}

pub fn parse_retry_after_at(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }

    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER));
    }

    // Reject negative integer values instead of letting parse_http_date fail ambiguously.
    if raw.starts_with('-') {
        return None;
    }

    let date = httpdate::parse_http_date(raw).ok()?;
    let delta = date.duration_since(now).unwrap_or(Duration::ZERO);
    Some(delta.min(MAX_RETRY_AFTER))
}

pub fn compute_backoff_delay(attempt: usize, retry_after: Option<Duration>) -> Duration {
    if let Some(delay) = retry_after {
        return delay.min(MAX_RETRY_AFTER);
    }

    let shift = attempt.saturating_sub(1).min(8) as u32;
    let base_ms = 250u64.saturating_mul(1u64 << shift);
    let capped_ms = base_ms.min(MAX_BACKOFF.as_millis() as u64);

    // Lightweight deterministic ±15% jitter without adding an RNG dependency.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let mix = nanos ^ ((attempt as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let jitter_pct = (mix % 31) as i64 - 15; // [-15, +15]
    let adjusted_ms = ((capped_ms as i64) * (100 + jitter_pct) / 100).max(50) as u64;
    Duration::from_millis(adjusted_ms)
}

pub async fn sleep_retry_backoff(
    attempt: usize,
    retry_after: Option<Duration>,
    cancel: &CancelToken,
) -> Result<(), AppError> {
    let delay = compute_backoff_delay(attempt, retry_after);
    if delay.is_zero() {
        return if cancel.is_canceled() {
            Err(AppError::Canceled("download canceled".into()))
        } else {
            Ok(())
        };
    }
    tokio::select! {
        _ = cancel.cancelled() => Err(AppError::Canceled("download canceled".into())),
        _ = tokio::time::sleep(delay) => Ok(()),
    }
}
