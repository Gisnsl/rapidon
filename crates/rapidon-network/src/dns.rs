//! DNS caching (spec §4 "DNS Caching").
//!
//! [`CachingDnsResolver`] wraps an upstream resolver (the OS
//! `getaddrinfo` path by default, exactly what reqwest would use
//! without us) with a TTL cache: repeat lookups for a host inside the
//! TTL are answered from memory with no syscall, expired entries are
//! re-resolved, the cache is bounded (`max_entries`, earliest-expiry
//! eviction), and failures are only cached when `negative_ttl` is set.
//! Hit/miss statistics are exposed so the cache's effect is provable,
//! not assumed. The client enables it by default (60s TTL); disable
//! with `ClientConfig { dns_cache: None, .. }` or tune the TTL.
//!
//! Note: `socks5h://` proxies resolve remotely and never touch this
//! cache; IP-literal URLs skip DNS entirely.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Upstream resolution the cache sits in front of. Implement this to
/// plug in a custom resolver (tests, split-horizon DNS, ...); the
/// returned addresses' ports are overridden by the URL's port, per
/// reqwest's resolver contract.
pub trait DnsResolver: Send + Sync {
    fn resolve(
        &self,
        host: &str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send>>;
}

/// The OS resolver (`getaddrinfo` via tokio), same as reqwest's
/// default.
#[derive(Debug, Default, Clone, Copy)]
pub struct GaiDnsResolver;

impl DnsResolver for GaiDnsResolver {
    fn resolve(
        &self,
        host: &str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send>> {
        let host = host.to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| format!("DNS lookup for {host:?} failed: {e}"))?
                .collect();
            if addrs.is_empty() {
                return Err(format!("DNS lookup for {host:?} returned no addresses"));
            }
            Ok(addrs)
        })
    }
}

/// Fixed host → addresses mapping (the equivalent of `/etc/hosts`
/// entries or reqwest's `resolve_to_addrs`, but composable with the
/// cache and usable for WebSocket connects too). Unknown hosts are an
/// error unless a fallback resolver is supplied.
#[derive(Default)]
pub struct StaticDnsResolver {
    map: HashMap<String, Vec<SocketAddr>>,
    fallback: Option<Arc<dyn DnsResolver>>,
}

impl StaticDnsResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(mut self, host: impl Into<String>, addrs: Vec<SocketAddr>) -> Self {
        self.map.insert(host.into().to_ascii_lowercase(), addrs);
        self
    }

    pub fn with_fallback(mut self, fallback: Arc<dyn DnsResolver>) -> Self {
        self.fallback = Some(fallback);
        self
    }
}

impl DnsResolver for StaticDnsResolver {
    fn resolve(
        &self,
        host: &str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send>> {
        if let Some(addrs) = self.map.get(&host.to_ascii_lowercase()) {
            let addrs = addrs.clone();
            return Box::pin(async move { Ok(addrs) });
        }
        match &self.fallback {
            Some(fallback) => fallback.resolve(host),
            None => {
                let host = host.to_string();
                Box::pin(async move {
                    Err(format!("no static DNS entry for {host:?}"))
                })
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct DnsCacheConfig {
    /// How long a successful answer is reused. Default: 60s.
    pub ttl: Duration,
    /// Bound on cached hosts. Default: 1024. `0` disables storing
    /// (every lookup goes upstream, statistics still count).
    pub max_entries: usize,
    /// Cache failures for this long when set. Default: `None`
    /// (failures are never cached, so a transient outage is retried
    /// on the next request).
    pub negative_ttl: Option<Duration>,
}

impl Default for DnsCacheConfig {
    fn default() -> Self {
        Self {
            ttl: Duration::from_secs(60),
            max_entries: 1024,
            negative_ttl: None,
        }
    }
}

impl DnsCacheConfig {
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DnsCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub negative_hits: u64,
    pub evictions: u64,
    pub entries: usize,
}

struct Entry {
    result: Result<Vec<SocketAddr>, String>,
    expires: Instant,
}

struct State {
    config: DnsCacheConfig,
    upstream: Arc<dyn DnsResolver>,
    cache: Mutex<HashMap<String, Entry>>,
    hits: AtomicU64,
    misses: AtomicU64,
    negative_hits: AtomicU64,
    evictions: AtomicU64,
}

/// TTL DNS cache in front of an upstream resolver. Cheap to clone;
/// all clones share the cache and statistics.
#[derive(Clone)]
pub struct CachingDnsResolver {
    state: Arc<State>,
}

impl std::fmt::Debug for CachingDnsResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachingDnsResolver")
            .field("config", &self.state.config)
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl CachingDnsResolver {
    /// Cache in front of the OS resolver.
    pub fn new(config: DnsCacheConfig) -> Self {
        Self::with_upstream(config, Arc::new(GaiDnsResolver))
    }

    pub fn with_upstream(config: DnsCacheConfig, upstream: Arc<dyn DnsResolver>) -> Self {
        Self {
            state: Arc::new(State {
                config,
                upstream,
                cache: Mutex::new(HashMap::new()),
                hits: AtomicU64::new(0),
                misses: AtomicU64::new(0),
                negative_hits: AtomicU64::new(0),
                evictions: AtomicU64::new(0),
            }),
        }
    }

    pub fn config(&self) -> &DnsCacheConfig {
        &self.state.config
    }

    pub fn stats(&self) -> DnsCacheStats {
        DnsCacheStats {
            hits: self.state.hits.load(Ordering::Relaxed),
            misses: self.state.misses.load(Ordering::Relaxed),
            negative_hits: self.state.negative_hits.load(Ordering::Relaxed),
            evictions: self.state.evictions.load(Ordering::Relaxed),
            entries: self.state.cache.lock().unwrap().len(),
        }
    }

    pub fn clear(&self) {
        self.state.cache.lock().unwrap().clear();
    }

    /// Resolve `host`, from cache when fresh. Hostnames are matched
    /// case-insensitively.
    pub async fn resolve_host(&self, host: &str) -> Result<Vec<SocketAddr>, String> {
        let key = host.to_ascii_lowercase();
        let now = Instant::now();
        {
            let mut cache = self.state.cache.lock().unwrap();
            match cache.get(&key) {
                Some(entry) if entry.expires > now => {
                    let result = entry.result.clone();
                    match &result {
                        Ok(_) => self.state.hits.fetch_add(1, Ordering::Relaxed),
                        Err(_) => self.state.negative_hits.fetch_add(1, Ordering::Relaxed),
                    };
                    return result;
                }
                Some(_) => {
                    cache.remove(&key);
                }
                None => {}
            }
        }
        self.state.misses.fetch_add(1, Ordering::Relaxed);
        let result = self.state.upstream.resolve(host).await;
        let ttl = match &result {
            Ok(_) => Some(self.state.config.ttl),
            Err(_) => self.state.config.negative_ttl,
        };
        if let Some(ttl) = ttl {
            if self.state.config.max_entries > 0 && !ttl.is_zero() {
                let mut cache = self.state.cache.lock().unwrap();
                if !cache.contains_key(&key) {
                    while cache.len() >= self.state.config.max_entries {
                        // Evict the entry closest to expiring anyway.
                        let victim = cache
                            .iter()
                            .min_by_key(|(_, e)| e.expires)
                            .map(|(k, _)| k.clone());
                        match victim {
                            Some(victim) => {
                                cache.remove(&victim);
                                self.state.evictions.fetch_add(1, Ordering::Relaxed);
                            }
                            None => break,
                        }
                    }
                }
                cache.insert(
                    key,
                    Entry {
                        result: result.clone(),
                        expires: Instant::now() + ttl,
                    },
                );
            }
        }
        result
    }
}

impl DnsResolver for CachingDnsResolver {
    fn resolve(
        &self,
        host: &str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send>> {
        let this = self.clone();
        let host = host.to_string();
        Box::pin(async move { this.resolve_host(&host).await })
    }
}

/// reqwest integration: the cache *is* the client's resolver, so
/// every connection the transport opens (direct HTTP/HTTPS, HTTP
/// proxy target lookups that happen locally, SOCKS5 with local DNS)
/// goes through it.
impl reqwest::dns::Resolve for CachingDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let this = self.clone();
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs = this
                .resolve_host(&host)
                .await
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })?;
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Adapter letting a bare custom upstream (no cache) act as reqwest's
/// resolver.
pub(crate) struct UpstreamAdapter(pub Arc<dyn DnsResolver>);

impl reqwest::dns::Resolve for UpstreamAdapter {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let upstream = self.0.clone();
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs = upstream
                .resolve(&host)
                .await
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })?;
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct CountingResolver {
        calls: Arc<AtomicUsize>,
        fail: bool,
    }

    impl DnsResolver for CountingResolver {
        fn resolve(
            &self,
            _host: &str,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let fail = self.fail;
            Box::pin(async move {
                if fail {
                    Err("boom".to_string())
                } else {
                    Ok(vec!["127.0.0.1:0".parse().unwrap()])
                }
            })
        }
    }

    #[tokio::test]
    async fn caches_until_ttl_then_reresolves() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = CachingDnsResolver::with_upstream(
            DnsCacheConfig::with_ttl(Duration::from_millis(120)),
            Arc::new(CountingResolver {
                calls: calls.clone(),
                fail: false,
            }),
        );
        for _ in 0..5 {
            cache.resolve_host("Example.COM").await.unwrap();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "upstream hit once");
        let stats = cache.stats();
        assert_eq!((stats.hits, stats.misses, stats.entries), (4, 1, 1));

        tokio::time::sleep(Duration::from_millis(160)).await;
        cache.resolve_host("example.com").await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2, "expired entry re-resolved");
        assert_eq!(cache.stats().misses, 2);
    }

    #[tokio::test]
    async fn failures_not_cached_by_default_but_negative_ttl_caches() {
        let calls = Arc::new(AtomicUsize::new(0));
        let upstream = Arc::new(CountingResolver {
            calls: calls.clone(),
            fail: true,
        });
        let cache = CachingDnsResolver::with_upstream(
            DnsCacheConfig::default(),
            upstream.clone(),
        );
        assert!(cache.resolve_host("nope.test").await.is_err());
        assert!(cache.resolve_host("nope.test").await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let mut config = DnsCacheConfig::default();
        config.negative_ttl = Some(Duration::from_secs(60));
        let cache = CachingDnsResolver::with_upstream(config, upstream);
        assert!(cache.resolve_host("nope.test").await.is_err());
        assert!(cache.resolve_host("nope.test").await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 3, "second failure from cache");
        assert_eq!(cache.stats().negative_hits, 1);
    }

    #[tokio::test]
    async fn bounded_cache_evicts() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut config = DnsCacheConfig::default();
        config.max_entries = 2;
        let cache = CachingDnsResolver::with_upstream(
            config,
            Arc::new(CountingResolver {
                calls: calls.clone(),
                fail: false,
            }),
        );
        for host in ["a.test", "b.test", "c.test", "d.test"] {
            cache.resolve_host(host).await.unwrap();
        }
        let stats = cache.stats();
        assert_eq!(stats.entries, 2);
        assert_eq!(stats.evictions, 2);
    }
}
