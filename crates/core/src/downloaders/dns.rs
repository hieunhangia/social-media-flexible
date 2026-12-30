use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

pub const DEFAULT_DNS_CACHE_TTL: Duration = Duration::from_secs(300);
const MAX_DNS_CACHE_ENTRIES: usize = 512;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub type LookupFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send>> + Send + Sync,
>;

struct CacheEntry {
    v4: Vec<IpAddr>,
    v6: Vec<IpAddr>,
    expires_at: Instant,
    cursor: AtomicUsize,
}

impl CacheEntry {
    fn from_ips(ips: Vec<IpAddr>, expires_at: Instant) -> Self {
        let mut v4 = Vec::new();
        let mut v6 = Vec::new();
        for ip in ips {
            match ip {
                IpAddr::V4(_) if !v4.contains(&ip) => v4.push(ip),
                IpAddr::V6(_) if !v6.contains(&ip) => v6.push(ip),
                _ => {}
            }
        }
        Self {
            v4,
            v6,
            expires_at,
            cursor: AtomicUsize::new(0),
        }
    }

    fn is_fresh(&self, now: Instant) -> bool {
        now < self.expires_at
    }

    fn next_rotated_ips(&self) -> Vec<IpAddr> {
        let total = self.v4.len() + self.v6.len();
        let mut out = Vec::with_capacity(total);
        let idx = self.cursor.fetch_add(1, Ordering::Relaxed);

        if !self.v4.is_empty() {
            let start = idx % self.v4.len();
            out.extend_from_slice(&self.v4[start..]);
            out.extend_from_slice(&self.v4[..start]);
        }
        if !self.v6.is_empty() {
            let start = idx % self.v6.len();
            out.extend_from_slice(&self.v6[start..]);
            out.extend_from_slice(&self.v6[..start]);
        }
        out
    }
}

struct ResolverInner {
    ttl: Duration,
    cache: RwLock<HashMap<String, CacheEntry>>,
    in_flight: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    lookup: LookupFn,
}

/// Async DNS cache with per-host single-flight coalescing and multi-IP round-robin.
/// IPv4 addresses are always placed before IPv6 to avoid blackhole timeouts on IPv4-only hosts.
#[derive(Clone)]
pub struct CachedMultiIpResolver {
    inner: Arc<ResolverInner>,
}

impl CachedMultiIpResolver {
    pub fn new(ttl: Duration) -> Self {
        let lookup: LookupFn = Arc::new(|host: String| {
            Box::pin(async move {
                let addrs = tokio::net::lookup_host((host.as_str(), 0)).await?;
                let mut ips = Vec::new();
                for addr in addrs {
                    let ip = addr.ip();
                    if !ips.contains(&ip) {
                        ips.push(ip);
                    }
                }
                Ok(ips)
            })
        });
        Self::with_lookup(ttl, lookup)
    }

    pub(crate) fn with_lookup(ttl: Duration, lookup: LookupFn) -> Self {
        Self {
            inner: Arc::new(ResolverInner {
                ttl,
                cache: RwLock::new(HashMap::new()),
                in_flight: Mutex::new(HashMap::new()),
                lookup,
            }),
        }
    }

    pub async fn resolve_ips(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        let normalized = normalize_host(host);
        if normalized.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot resolve empty host",
            ));
        }

        if let Ok(ip) = normalized.parse::<IpAddr>() {
            return Ok(vec![ip]);
        }

        let now = Instant::now();
        if let Some(ips) = self.read_fresh(&normalized, now) {
            return Ok(ips);
        }

        // Single-flight per host so concurrent cold sockets issue only one OS DNS lookup.
        let flight = self.get_or_insert_flight(&normalized);
        let _guard = flight.lock().await;

        let now = Instant::now();
        if let Some(ips) = self.read_fresh(&normalized, now) {
            return Ok(ips);
        }

        match (self.inner.lookup)(normalized.clone()).await {
            Ok(ips) if !ips.is_empty() => {
                let entry = CacheEntry::from_ips(ips, Instant::now() + self.inner.ttl);
                let rotated = entry.next_rotated_ips();
                self.insert_entry(normalized, entry);
                Ok(rotated)
            }
            Ok(_) => {
                if let Some(stale) = self.read_stale(&normalized) {
                    tracing::warn!(host = %normalized, "DNS returned empty list; serving stale cache");
                    return Ok(stale);
                }
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("DNS lookup returned no addresses for '{normalized}'"),
                ))
            }
            Err(err) => {
                if let Some(stale) = self.read_stale(&normalized) {
                    tracing::warn!(host = %normalized, %err, "DNS lookup failed; serving stale cache");
                    return Ok(stale);
                }
                Err(err)
            }
        }
    }

    pub async fn resolve_addrs(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        let ips = self.resolve_ips(host).await?;
        Ok(ips.into_iter().map(|ip| SocketAddr::new(ip, port)).collect())
    }

    fn read_fresh(&self, key: &str, now: Instant) -> Option<Vec<IpAddr>> {
        let guard = self.inner.cache.read().unwrap_or_else(|e| e.into_inner());
        let entry = guard.get(key)?;
        if entry.is_fresh(now) {
            Some(entry.next_rotated_ips())
        } else {
            None
        }
    }

    fn read_stale(&self, key: &str) -> Option<Vec<IpAddr>> {
        let guard = self.inner.cache.read().unwrap_or_else(|e| e.into_inner());
        guard.get(key).map(CacheEntry::next_rotated_ips)
    }

    fn insert_entry(&self, key: String, entry: CacheEntry) {
        let mut guard = self.inner.cache.write().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_DNS_CACHE_ENTRIES && !guard.contains_key(&key) {
            let now = Instant::now();
            guard.retain(|_, v| v.is_fresh(now));
            if guard.len() >= MAX_DNS_CACHE_ENTRIES
                && let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, v)| v.expires_at)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
        }
        guard.insert(key, entry);
    }

    fn get_or_insert_flight(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.len() > MAX_DNS_CACHE_ENTRIES {
            guard.retain(|_, v| Arc::strong_count(v) > 1);
        }
        Arc::clone(
            guard
                .entry(key.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }
}

impl Resolve for CachedMultiIpResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let resolver = self.clone();
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = resolver
                .resolve_addrs(&host, 0)
                .await
                .map_err(|err| -> BoxError { Box::new(err) })?;
            let iter: Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

fn normalize_host(host: &str) -> String {
    let trimmed = host.trim();
    let stripped = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    stripped.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::sync::atomic::AtomicBool;

    #[tokio::test]
    async fn caches_and_deduplicates_concurrent_lookups() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_fn = Arc::clone(&calls);
        let resolver = CachedMultiIpResolver::with_lookup(
            Duration::from_secs(60),
            Arc::new(move |_host| {
                let calls_fn = Arc::clone(&calls_fn);
                Box::pin(async move {
                    calls_fn.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    Ok(vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))])
                })
            }),
        );

        let mut tasks = Vec::new();
        for _ in 0..12 {
            let r = resolver.clone();
            tasks.push(tokio::spawn(async move {
                r.resolve_ips("CDN.Example.COM").await.expect("resolve")
            }));
        }
        for t in tasks {
            let ips = t.await.expect("join");
            assert_eq!(ips, vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))]);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Subsequent warm lookup must hit cache.
        let ips = resolver.resolve_ips("cdn.example.com").await.expect("warm");
        assert_eq!(ips, vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn rotates_multi_ip_v4_before_v6() {
        let v4_a = IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1));
        let v4_b = IpAddr::V4(Ipv4Addr::new(2, 2, 2, 2));
        let v4_c = IpAddr::V4(Ipv4Addr::new(3, 3, 3, 3));
        let v6_a = IpAddr::V6(Ipv6Addr::LOCALHOST);

        let resolver = CachedMultiIpResolver::with_lookup(
            Duration::from_secs(60),
            Arc::new(move |_| {
                Box::pin(async move { Ok(vec![v6_a, v4_a, v4_b, v4_c]) })
            }),
        );

        let r0 = resolver.resolve_ips("edge.cdn.test").await.expect("r0");
        let r1 = resolver.resolve_ips("edge.cdn.test").await.expect("r1");
        let r2 = resolver.resolve_ips("edge.cdn.test").await.expect("r2");
        let r3 = resolver.resolve_ips("edge.cdn.test").await.expect("r3");

        assert_eq!(r0, vec![v4_a, v4_b, v4_c, v6_a]);
        assert_eq!(r1, vec![v4_b, v4_c, v4_a, v6_a]);
        assert_eq!(r2, vec![v4_c, v4_a, v4_b, v6_a]);
        assert_eq!(r3, vec![v4_a, v4_b, v4_c, v6_a]);
    }

    #[tokio::test]
    async fn refreshes_after_ttl_and_falls_back_to_stale_on_error() {
        let calls = Arc::new(AtomicUsize::new(0));
        let fail_mode = Arc::new(AtomicBool::new(false));
        let calls_fn = Arc::clone(&calls);
        let fail_fn = Arc::clone(&fail_mode);

        let resolver = CachedMultiIpResolver::with_lookup(
            Duration::from_millis(30),
            Arc::new(move |_| {
                let calls_fn = Arc::clone(&calls_fn);
                let fail_fn = Arc::clone(&fail_fn);
                Box::pin(async move {
                    let n = calls_fn.fetch_add(1, Ordering::SeqCst) + 1;
                    if fail_fn.load(Ordering::SeqCst) {
                        return Err(io::Error::other("simulated DNS outage"));
                    }
                    Ok(vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, n as u8))])
                })
            }),
        );

        let first = resolver.resolve_ips("ttl.test").await.expect("first");
        assert_eq!(first, vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))]);

        tokio::time::sleep(Duration::from_millis(45)).await;
        let second = resolver.resolve_ips("ttl.test").await.expect("second");
        assert_eq!(second, vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2))]);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        fail_mode.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(45)).await;
        let stale = resolver.resolve_ips("ttl.test").await.expect("stale fallback");
        assert_eq!(stale, vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2))]);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn ip_literal_skips_lookup() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_fn = Arc::clone(&calls);
        let resolver = CachedMultiIpResolver::with_lookup(
            Duration::from_secs(60),
            Arc::new(move |_| {
                calls_fn.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Err(io::Error::other("should not be called")) })
            }),
        );

        let v4 = resolver.resolve_ips("127.0.0.1").await.expect("v4 literal");
        let v6 = resolver.resolve_ips("[::1]").await.expect("v6 literal");
        assert_eq!(v4, vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        assert_eq!(v6, vec![IpAddr::V6(Ipv6Addr::LOCALHOST)]);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}
