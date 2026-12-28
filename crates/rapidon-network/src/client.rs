//! Async HTTP client built on reqwest + rustls.
//!
//! Features (all exercised by `tests/integration.rs` against local
//! servers): GET/POST/PUT/DELETE/HEAD, custom headers, JSON bodies,
//! cookie jar, configurable redirect limit, gzip/brotli/deflate
//! decompression, timeouts, connection pooling / keep-alive, HTTP and
//! SOCKS5 proxies with auth (a configured proxy that fails produces an
//! error — there is never a silent direct-connection fallback),
//! streaming response bodies, and HTTP/2 (ALPN over TLS, plus optional
//! prior-knowledge h2c).

use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use reqwest::cookie::Jar;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode, Url, Version};
use serde::Serialize;

use crate::cancel::CancellationToken;
use crate::dns::{CachingDnsResolver, DnsCacheConfig, DnsCacheStats, DnsResolver, UpstreamAdapter};
use crate::error::{NetworkError, Result};
use crate::multipart::MultipartForm;
use crate::proxy::{check_proxy_health, ProxyHealth};
use crate::observer::{
    truncate_body, ExchangeObserver, ExchangeRecord, RecordedRequest, RecordedResponse,
};

/// Proxy configuration. The URL carries scheme, host, port and optional
/// credentials, e.g. `http://user:pass@127.0.0.1:8080` or
/// `socks5h://user:pass@127.0.0.1:1080`.
#[derive(Debug, Clone)]
pub struct ProxyConfig {
    url: String,
}

impl ProxyConfig {
    /// Validate and wrap a proxy URL. Supported schemes: `http`,
    /// `https`, `socks5`, `socks5h` (remote DNS).
    pub fn new(url: impl Into<String>) -> Result<Self> {
        let url = url.into();
        let parsed = Url::parse(&url)
            .map_err(|e| NetworkError::InvalidProxy(format!("{url:?}: {e}")))?;
        match parsed.scheme() {
            "http" | "https" | "socks5" | "socks5h" => {}
            other => {
                return Err(NetworkError::InvalidProxy(format!(
                    "unsupported proxy scheme {other:?} (expected http, https, socks5 or socks5h)"
                )))
            }
        }
        if parsed.host_str().is_none() {
            return Err(NetworkError::InvalidProxy(format!(
                "proxy URL {url:?} has no host"
            )));
        }
        Ok(Self { url })
    }

    pub fn http(host: &str, port: u16) -> Result<Self> {
        Self::new(format!("http://{host}:{port}"))
    }

    pub fn http_with_auth(host: &str, port: u16, username: &str, password: &str) -> Result<Self> {
        Self::new(format!(
            "http://{}:{}@{host}:{port}",
            percent_encode_userinfo(username),
            percent_encode_userinfo(password)
        ))
    }

    pub fn socks5(host: &str, port: u16) -> Result<Self> {
        Self::new(format!("socks5://{host}:{port}"))
    }

    pub fn socks5_with_auth(
        host: &str,
        port: u16,
        username: &str,
        password: &str,
    ) -> Result<Self> {
        Self::new(format!(
            "socks5://{}:{}@{host}:{port}",
            percent_encode_userinfo(username),
            percent_encode_userinfo(password)
        ))
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn scheme(&self) -> &str {
        self.url.split("://").next().unwrap_or("")
    }

    /// URL with the password masked, safe for logs/capabilities.
    pub fn redacted_url(&self) -> String {
        match Url::parse(&self.url) {
            Ok(mut url) => {
                if url.password().is_some() {
                    let _ = url.set_password(Some("***"));
                }
                url.to_string()
            }
            Err(_) => "<invalid proxy url>".to_string(),
        }
    }

    // health_check() lives in crate::proxy.
}

fn percent_encode_userinfo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[derive(Clone)]
pub struct ClientConfig {
    /// Total request timeout (connect + send + read). `None` = no total
    /// timeout. Default: 30s.
    pub timeout: Option<Duration>,
    /// TCP/TLS connect timeout. Default: 10s.
    pub connect_timeout: Option<Duration>,
    /// Redirect policy: `None` = transport default (follow up to 10),
    /// `Some(0)` = do not follow, `Some(n)` = follow at most `n`.
    pub redirect_limit: Option<usize>,
    pub user_agent: Option<String>,
    /// When set, ALL requests go through this proxy. If the proxy is
    /// unreachable the request errors; there is no direct fallback.
    pub proxy: Option<ProxyConfig>,
    /// Max idle pooled connections kept per host. Default: 32.
    pub pool_max_idle_per_host: usize,
    /// How long idle pooled connections are kept. Default: 90s.
    pub pool_idle_timeout: Option<Duration>,
    pub tcp_keepalive: Option<Duration>,
    /// HTTP/2 prior knowledge (h2c) for cleartext URLs. HTTP/2 over
    /// TLS is negotiated via ALPN regardless of this flag.
    pub http2_prior_knowledge: bool,
    /// Automatic gzip/brotli/deflate decompression. Default: true.
    pub compression: bool,
    pub default_headers: Vec<(String, String)>,
    /// Enable the cookie jar. Default: true.
    pub enable_cookies: bool,
    /// Supply a shared jar (e.g. to share cookies between clients).
    /// When `None` and cookies are enabled, the client creates its own.
    pub cookie_jar: Option<Arc<Jar>>,
    /// Capture hook; see `observer` module docs for exact semantics.
    pub observer: Option<Arc<dyn ExchangeObserver>>,
    /// Truncate request/response bodies in observer records to this
    /// many bytes. `None` = record bodies in full.
    pub capture_body_limit: Option<usize>,
    /// DNS cache in front of the resolver. Default: enabled, 60s
    /// TTL (see `dns` module). `None` disables caching.
    pub dns_cache: Option<DnsCacheConfig>,
    /// Custom upstream resolver the DNS cache sits in front of
    /// (default: the OS resolver). With `dns_cache: None` the
    /// upstream is used directly.
    pub dns_upstream: Option<Arc<dyn DnsResolver>>,
    /// Extra TLS root certificates (PEM) to trust in addition to the
    /// webpki roots, e.g. a private CA. Verification stays on.
    pub root_certificates_pem: Vec<Vec<u8>>,
    /// HTTP/3 prior knowledge: send requests over QUIC without
    /// waiting for Alt-Svc discovery. Requires the `http3` cargo
    /// feature (and reqwest's `reqwest_unstable` cfg); requesting it
    /// in a build without the feature is an explicit error at client
    /// construction, never a silent HTTP/2 downgrade.
    pub http3_prior_knowledge: bool,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            timeout: Some(Duration::from_secs(30)),
            connect_timeout: Some(Duration::from_secs(10)),
            redirect_limit: None,
            user_agent: Some(concat!("RAPIDON/", env!("CARGO_PKG_VERSION")).to_string()),
            proxy: None,
            pool_max_idle_per_host: 32,
            pool_idle_timeout: Some(Duration::from_secs(90)),
            tcp_keepalive: Some(Duration::from_secs(60)),
            http2_prior_knowledge: false,
            compression: true,
            default_headers: Vec::new(),
            enable_cookies: true,
            cookie_jar: None,
            observer: None,
            capture_body_limit: None,
            dns_cache: Some(DnsCacheConfig::default()),
            dns_upstream: None,
            root_certificates_pem: Vec::new(),
            http3_prior_knowledge: false,
        }
    }
}

impl ClientConfig {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = Some(d);
        self
    }
    pub fn redirect_limit(mut self, n: usize) -> Self {
        self.redirect_limit = Some(n);
        self
    }
    pub fn proxy(mut self, p: ProxyConfig) -> Self {
        self.proxy = Some(p);
        self
    }
    pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
        self.user_agent = Some(ua.into());
        self
    }
    pub fn observer(mut self, o: Arc<dyn ExchangeObserver>) -> Self {
        self.observer = Some(o);
        self
    }
    /// Tune the DNS cache TTL (cache stays enabled).
    pub fn dns_cache_ttl(mut self, ttl: Duration) -> Self {
        self.dns_cache = Some(DnsCacheConfig::with_ttl(ttl));
        self
    }
    pub fn disable_dns_cache(mut self) -> Self {
        self.dns_cache = None;
        self
    }
    pub fn add_root_certificate_pem(mut self, pem: impl Into<Vec<u8>>) -> Self {
        self.root_certificates_pem.push(pem.into());
        self
    }
    pub fn http3_prior_knowledge(mut self, enabled: bool) -> Self {
        self.http3_prior_knowledge = enabled;
        self
    }
}

#[derive(Clone)]
pub struct NetworkClient {
    inner: reqwest::Client,
    cookie_jar: Option<Arc<Jar>>,
    observer: Option<Arc<dyn ExchangeObserver>>,
    capture_body_limit: Option<usize>,
    dns_cache: Option<Arc<CachingDnsResolver>>,
    proxy: Option<ProxyConfig>,
    http3_prior_knowledge: bool,
}

impl std::fmt::Debug for NetworkClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkClient")
            .field("proxy", &self.proxy.as_ref().map(|p| p.redacted_url()))
            .field("dns_cache", &self.dns_cache.as_ref().map(|c| c.stats()))
            .field("cookies", &self.cookie_jar.is_some())
            .finish_non_exhaustive()
    }
}

impl NetworkClient {
    pub fn new(config: ClientConfig) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .pool_max_idle_per_host(config.pool_max_idle_per_host)
            .gzip(config.compression)
            .brotli(config.compression)
            .deflate(config.compression)
            .zstd(config.compression);
        if let Some(t) = config.timeout {
            builder = builder.timeout(t);
        }
        if let Some(t) = config.connect_timeout {
            builder = builder.connect_timeout(t);
        }
        if let Some(t) = config.pool_idle_timeout {
            builder = builder.pool_idle_timeout(t);
        }
        if let Some(t) = config.tcp_keepalive {
            builder = builder.tcp_keepalive(t);
        }
        if let Some(ua) = &config.user_agent {
            builder = builder.user_agent(ua);
        }
        builder = match config.redirect_limit {
            None => builder,
            Some(0) => builder.redirect(reqwest::redirect::Policy::none()),
            Some(n) => builder.redirect(reqwest::redirect::Policy::limited(n)),
        };
        if config.http2_prior_knowledge {
            builder = builder.http2_prior_knowledge();
        }
        if !config.default_headers.is_empty() {
            let mut map = HeaderMap::new();
            for (name, value) in &config.default_headers {
                let hn = HeaderName::from_bytes(name.as_bytes()).map_err(|e| {
                    NetworkError::InvalidHeader {
                        name: name.clone(),
                        reason: e.to_string(),
                    }
                })?;
                let hv = HeaderValue::from_str(value).map_err(|e| {
                    NetworkError::InvalidHeader {
                        name: name.clone(),
                        reason: e.to_string(),
                    }
                })?;
                map.insert(hn, hv);
            }
            builder = builder.default_headers(map);
        }
        match &config.proxy {
            Some(proxy) => {
                let p = reqwest::Proxy::all(proxy.url())
                    .map_err(|e| NetworkError::InvalidProxy(e.to_string()))?;
                builder = builder.proxy(p);
            }
            // No configured proxy means direct — explicitly, so an
            // ambient HTTP_PROXY in the environment (or a system-proxy
            // feature unified in by another crate) can never silently
            // reroute traffic the user asked to send directly.
            None => {
                builder = builder.no_proxy();
            }
        }
        // DNS: caching resolver by default (60s TTL), custom upstream
        // honoured with or without the cache.
        let dns_cache = match (&config.dns_cache, &config.dns_upstream) {
            (Some(cache_config), Some(upstream)) => {
                let cache = Arc::new(CachingDnsResolver::with_upstream(
                    cache_config.clone(),
                    upstream.clone(),
                ));
                builder = builder.dns_resolver(cache.clone());
                Some(cache)
            }
            (Some(cache_config), None) => {
                let cache = Arc::new(CachingDnsResolver::new(cache_config.clone()));
                builder = builder.dns_resolver(cache.clone());
                Some(cache)
            }
            (None, Some(upstream)) => {
                builder = builder.dns_resolver(Arc::new(UpstreamAdapter(upstream.clone())));
                None
            }
            (None, None) => None,
        };
        for pem in &config.root_certificates_pem {
            let cert = reqwest::Certificate::from_pem(pem)
                .map_err(|e| NetworkError::Tls(format!("invalid root certificate PEM: {e}")))?;
            builder = builder.add_root_certificate(cert);
        }
        if config.http3_prior_knowledge && config.proxy.is_some() {
            // reqwest's HTTP/3 path does not tunnel through proxies;
            // combining them would silently bypass the proxy.
            return Err(NetworkError::Unsupported(
                "HTTP/3 with a proxy is not supported (the QUIC path cannot tunnel);                  refusing rather than bypassing the proxy"
                    .to_string(),
            ));
        }
        if config.http3_prior_knowledge {
            #[cfg(feature = "http3")]
            {
                builder = builder.http3_prior_knowledge();
            }
            #[cfg(not(feature = "http3"))]
            {
                return Err(NetworkError::Unsupported(
                    "HTTP/3 requested but this build lacks the `http3` cargo feature                      (reqwest unstable; see docs/round5-d.md)"
                        .to_string(),
                ));
            }
        }
        let cookie_jar = if config.enable_cookies {
            let jar = config.cookie_jar.clone().unwrap_or_else(|| Arc::new(Jar::default()));
            builder = builder.cookie_provider(jar.clone());
            Some(jar)
        } else {
            None
        };
        let inner = builder.build().map_err(NetworkError::from)?;
        Ok(Self {
            inner,
            cookie_jar,
            observer: config.observer.clone(),
            capture_body_limit: config.capture_body_limit,
            dns_cache,
            proxy: config.proxy.clone(),
            http3_prior_knowledge: config.http3_prior_knowledge,
        })
    }

    pub fn with_defaults() -> Result<Self> {
        Self::new(ClientConfig::default())
    }

    /// The cookie jar in use, if cookies are enabled. Share it via
    /// `ClientConfig::cookie_jar` to share cookies between clients.
    pub fn cookie_jar(&self) -> Option<Arc<Jar>> {
        self.cookie_jar.clone()
    }

    /// The DNS cache in use, if enabled (statistics, clearing).
    pub fn dns_cache(&self) -> Option<Arc<CachingDnsResolver>> {
        self.dns_cache.clone()
    }

    pub fn dns_cache_stats(&self) -> Option<DnsCacheStats> {
        self.dns_cache.as_ref().map(|c| c.stats())
    }

    /// The configured proxy, if any.
    pub fn proxy(&self) -> Option<&ProxyConfig> {
        self.proxy.as_ref()
    }

    /// Health-check the configured proxy on the wire (see
    /// `ProxyConfig::health_check`). `None` when no proxy is set.
    pub async fn proxy_health(
        &self,
        target: Option<&str>,
        timeout: Duration,
    ) -> Option<ProxyHealth> {
        match &self.proxy {
            Some(proxy) => Some(check_proxy_health(proxy, target, timeout).await),
            None => None,
        }
    }

    /// Insert a cookie into the jar, e.g.
    /// `set_cookie("https://example.com/", "session=abc; Path=/")`.
    pub fn set_cookie(&self, url: &str, cookie: &str) -> Result<()> {
        let jar = self.cookie_jar.as_ref().ok_or(NetworkError::CookiesDisabled)?;
        let url = Url::parse(url).map_err(|e| NetworkError::InvalidUrl(e.to_string()))?;
        jar.add_cookie_str(cookie, &url);
        Ok(())
    }

    pub fn request(&self, method: Method, url: impl Into<String>) -> RequestBuilder {
        RequestBuilder {
            client: self.clone(),
            method,
            url: url.into(),
            headers: Vec::new(),
            query: Vec::new(),
            body: None,
            content_type: None,
            timeout: None,
            deferred_error: None,
            cancel_token: None,
            version: None,
        }
    }

    pub fn get(&self, url: impl Into<String>) -> RequestBuilder {
        self.request(Method::GET, url)
    }
    pub fn post(&self, url: impl Into<String>) -> RequestBuilder {
        self.request(Method::POST, url)
    }
    pub fn put(&self, url: impl Into<String>) -> RequestBuilder {
        self.request(Method::PUT, url)
    }
    pub fn delete(&self, url: impl Into<String>) -> RequestBuilder {
        self.request(Method::DELETE, url)
    }
    pub fn head(&self, url: impl Into<String>) -> RequestBuilder {
        self.request(Method::HEAD, url)
    }
}

pub struct RequestBuilder {
    client: NetworkClient,
    method: Method,
    url: String,
    headers: Vec<(String, String)>,
    query: Vec<(String, String)>,
    body: Option<Bytes>,
    content_type: Option<String>,
    timeout: Option<Duration>,
    deferred_error: Option<NetworkError>,
    cancel_token: Option<CancellationToken>,
    version: Option<Version>,
}

impl RequestBuilder {
    /// Add a header. Invalid names/values are reported by `send()`.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn headers<I, K, V>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        for (k, v) in headers {
            self.headers.push((k.into(), v.into()));
        }
        self
    }

    pub fn query(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.push((key.into(), value.into()));
        self
    }

    pub fn body(mut self, body: impl Into<Bytes>) -> Self {
        self.body = Some(body.into());
        self
    }

    pub fn text_body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(Bytes::from(body.into()));
        if self.content_type.is_none() {
            self.content_type = Some("text/plain; charset=utf-8".to_string());
        }
        self
    }

    /// Serialize `value` as JSON and set `Content-Type: application/json`.
    pub fn json<T: Serialize>(mut self, value: &T) -> Self {
        match serde_json::to_vec(value) {
            Ok(bytes) => {
                self.body = Some(Bytes::from(bytes));
                self.content_type = Some("application/json".to_string());
            }
            Err(e) => self.deferred_error = Some(NetworkError::Json(e)),
        }
        self
    }

    /// `multipart/form-data` body (text/file parts). Encoding errors
    /// (e.g. a pinned boundary occurring in a part) are reported by
    /// `send()`.
    pub fn multipart(mut self, form: MultipartForm) -> Self {
        match form.encode() {
            Ok((content_type, body)) => {
                self.body = Some(body);
                self.content_type = Some(content_type);
            }
            Err(e) => {
                self.deferred_error = Some(NetworkError::InvalidRequest(e));
            }
        }
        self
    }

    /// Cancel this request (connect/send/body) by cancelling the
    /// token from any task. The request resolves to
    /// `NetworkError::Cancelled`; an already-cancelled token fails
    /// before any network traffic.
    pub fn cancel_token(mut self, token: CancellationToken) -> Self {
        self.cancel_token = Some(token);
        self
    }

    /// Request a specific HTTP version for this request (e.g.
    /// `Version::HTTP_3` on an HTTP/3-enabled client; reqwest only
    /// takes the QUIC path for requests marked HTTP/3).
    pub fn http_version(mut self, version: Version) -> Self {
        self.version = Some(version);
        self
    }

    /// Per-request total timeout, overriding the client default.
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = Some(d);
        self
    }

    /// Send the request. If an observer is attached to the client the
    /// response body is buffered (so it can be recorded) and the
    /// returned [`Response`] serves it from memory; otherwise the body
    /// is streamed from the connection on demand.
    pub async fn send(self) -> Result<Response> {
        let buffer = self.client.observer.is_some();
        self.execute(buffer).await
    }

    /// Always buffer the full response body before returning.
    pub async fn send_buffered(self) -> Result<Response> {
        self.execute(true).await
    }

    /// Never buffer: the observer (if any) receives metadata only.
    pub async fn send_streaming(self) -> Result<Response> {
        self.execute(false).await
    }

    async fn execute(self, buffer_body: bool) -> Result<Response> {
        let Some(token) = self.cancel_token.clone() else {
            return self.execute_inner(buffer_body).await;
        };
        // Snapshot for the observer record if cancellation wins the
        // race (the inner future is dropped and cannot record).
        let client = self.client.clone();
        let started_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let started = Instant::now();
        let snapshot = RecordedRequest {
            method: self.method.to_string(),
            url: self.url.clone(),
            headers: self.headers.clone(),
            body: self
                .body
                .as_ref()
                .map(|b| truncate_body(b, client.capture_body_limit).0),
            body_truncated: self
                .body
                .as_ref()
                .map(|b| truncate_body(b, client.capture_body_limit).1)
                .unwrap_or(false),
        };
        let record_cancelled = |client: &NetworkClient| {
            if let Some(observer) = &client.observer {
                observer.on_exchange(ExchangeRecord {
                    started_at_unix_ms,
                    duration: started.elapsed(),
                    request: snapshot.clone(),
                    response: None,
                    error: Some(NetworkError::Cancelled.to_string()),
                });
            }
        };
        if token.is_cancelled() {
            record_cancelled(&client);
            return Err(NetworkError::Cancelled);
        }
        tokio::select! {
            biased;
            _ = token.cancelled() => {
                record_cancelled(&client);
                Err(NetworkError::Cancelled)
            }
            result = self.execute_inner(buffer_body) => result,
        }
    }

    async fn execute_inner(self, buffer_body: bool) -> Result<Response> {
        if let Some(err) = self.deferred_error {
            return Err(err);
        }
        let client = self.client.clone();
        let started_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let started = Instant::now();

        // Build the recorded request view first (also validates headers).
        let mut recorded_headers: Vec<(String, String)> = Vec::new();
        let mut header_map = HeaderMap::new();
        for (name, value) in &self.headers {
            let hn = HeaderName::from_bytes(name.as_bytes()).map_err(|e| {
                NetworkError::InvalidHeader {
                    name: name.clone(),
                    reason: e.to_string(),
                }
            })?;
            let hv = HeaderValue::from_str(value).map_err(|e| NetworkError::InvalidHeader {
                name: name.clone(),
                reason: e.to_string(),
            })?;
            header_map.insert(hn, hv);
            recorded_headers.push((name.clone(), value.clone()));
        }
        if let Some(ct) = &self.content_type {
            if !header_map.contains_key(reqwest::header::CONTENT_TYPE) {
                header_map.insert(
                    reqwest::header::CONTENT_TYPE,
                    HeaderValue::from_str(ct).expect("static content type"),
                );
                recorded_headers.push(("content-type".to_string(), ct.clone()));
            }
        }

        let mut url = Url::parse(&self.url)
            .map_err(|e| NetworkError::InvalidUrl(format!("{:?}: {e}", self.url)))?;
        if !self.query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in &self.query {
                pairs.append_pair(k, v);
            }
        }
        let final_url_string = url.to_string();

        let (recorded_req_body, req_truncated) = match &self.body {
            Some(b) => {
                let (bytes, trunc) = truncate_body(b, client.capture_body_limit);
                (Some(bytes), trunc)
            }
            None => (None, false),
        };
        let recorded_request = RecordedRequest {
            method: self.method.to_string(),
            url: final_url_string,
            headers: recorded_headers,
            body: recorded_req_body,
            body_truncated: req_truncated,
        };

        let mut rb = client
            .inner
            .request(self.method.clone(), url)
            .headers(header_map);
        // HTTP/3 prior-knowledge clients mark every request HTTP/3
        // (reqwest takes the QUIC path only for such requests);
        // an explicit per-request version wins.
        if let Some(version) = self.version {
            rb = rb.version(version);
        } else if client.http3_prior_knowledge {
            rb = rb.version(Version::HTTP_3);
        }
        if let Some(body) = &self.body {
            rb = rb.body(body.clone());
        }
        if let Some(t) = self.timeout {
            rb = rb.timeout(t);
        }

        let result = rb.send().await.map_err(NetworkError::from);
        let resp = match result {
            Ok(r) => r,
            Err(err) => {
                if let Some(observer) = &client.observer {
                    observer.on_exchange(ExchangeRecord {
                        started_at_unix_ms,
                        duration: started.elapsed(),
                        request: recorded_request,
                        response: None,
                        error: Some(err.to_string()),
                    });
                }
                return Err(err);
            }
        };

        let status = resp.status();
        let version = resp.version();
        let resp_url = resp.url().clone();
        let resp_headers = resp.headers().clone();

        if buffer_body {
            match resp.bytes().await.map_err(NetworkError::from) {
                Ok(bytes) => {
                    if let Some(observer) = &client.observer {
                        let (recorded_body, trunc) =
                            truncate_body(&bytes, client.capture_body_limit);
                        observer.on_exchange(ExchangeRecord {
                            started_at_unix_ms,
                            duration: started.elapsed(),
                            request: recorded_request,
                            response: Some(RecordedResponse {
                                status: status.as_u16(),
                                http_version: version_string(version),
                                url: resp_url.to_string(),
                                headers: header_pairs(&resp_headers),
                                body: Some(recorded_body),
                                body_truncated: trunc,
                                mime_type: mime_type(&resp_headers),
                            }),
                            error: None,
                        });
                    }
                    Ok(Response {
                        status,
                        version,
                        url: resp_url,
                        headers: resp_headers,
                        body: ResponseBody::Buffered(bytes),
                        cancel_token: self.cancel_token.clone(),
                    })
                }
                Err(err) => {
                    if let Some(observer) = &client.observer {
                        observer.on_exchange(ExchangeRecord {
                            started_at_unix_ms,
                            duration: started.elapsed(),
                            request: recorded_request,
                            response: Some(RecordedResponse {
                                status: status.as_u16(),
                                http_version: version_string(version),
                                url: resp_url.to_string(),
                                headers: header_pairs(&resp_headers),
                                body: None,
                                body_truncated: false,
                                mime_type: mime_type(&resp_headers),
                            }),
                            error: Some(err.to_string()),
                        });
                    }
                    Err(err)
                }
            }
        } else {
            if let Some(observer) = &client.observer {
                observer.on_exchange(ExchangeRecord {
                    started_at_unix_ms,
                    duration: started.elapsed(),
                    request: recorded_request,
                    response: Some(RecordedResponse {
                        status: status.as_u16(),
                        http_version: version_string(version),
                        url: resp_url.to_string(),
                        headers: header_pairs(&resp_headers),
                        body: None,
                        body_truncated: false,
                        mime_type: mime_type(&resp_headers),
                    }),
                    error: None,
                });
            }
            Ok(Response {
                status,
                version,
                url: resp_url,
                headers: resp_headers,
                body: ResponseBody::Streaming(Box::new(resp)),
                cancel_token: self.cancel_token.clone(),
            })
        }
    }
}

enum ResponseBody {
    Streaming(Box<reqwest::Response>),
    Buffered(Bytes),
}

impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("version", &self.version)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

pub struct Response {
    status: StatusCode,
    version: Version,
    url: Url,
    headers: HeaderMap,
    body: ResponseBody,
    cancel_token: Option<CancellationToken>,
}

impl Response {
    pub fn status(&self) -> StatusCode {
        self.status
    }
    pub fn version(&self) -> Version {
        self.version
    }
    /// Final URL after redirects.
    pub fn url(&self) -> &Url {
        &self.url
    }
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
    pub fn content_type(&self) -> Option<String> {
        mime_type(&self.headers)
    }
    pub fn is_success(&self) -> bool {
        self.status.is_success()
    }

    pub async fn bytes(self) -> Result<Bytes> {
        if let Some(token) = &self.cancel_token {
            if token.is_cancelled() {
                return Err(NetworkError::Cancelled);
            }
        }
        match self.body {
            ResponseBody::Buffered(b) => Ok(b),
            ResponseBody::Streaming(resp) => {
                let fut = resp.bytes();
                match &self.cancel_token {
                    Some(token) => {
                        tokio::select! {
                            biased;
                            _ = token.cancelled() => Err(NetworkError::Cancelled),
                            result = fut => result.map_err(NetworkError::from),
                        }
                    }
                    None => fut.await.map_err(NetworkError::from),
                }
            }
        }
    }

    pub async fn text(self) -> Result<String> {
        let bytes = self.bytes().await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub async fn json<T: serde::de::DeserializeOwned>(self) -> Result<T> {
        let bytes = self.bytes().await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Stream the body in chunks as they arrive (a single chunk when
    /// the body was buffered for capture).
    pub fn bytes_stream(
        self,
    ) -> Pin<Box<dyn Stream<Item = Result<Bytes>> + Send>> {
        let token = self.cancel_token.clone();
        let inner: Pin<Box<dyn Stream<Item = Result<Bytes>> + Send>> = match self.body {
            ResponseBody::Buffered(b) => {
                Box::pin(futures_util::stream::once(async move { Ok(b) }))
            }
            ResponseBody::Streaming(resp) => Box::pin(
                resp.bytes_stream()
                    .map(|chunk| chunk.map_err(NetworkError::from)),
            ),
        };
        match token {
            None => inner,
            Some(token) => Box::pin(futures_util::stream::unfold(
                (inner, token, false),
                |(mut inner, token, done)| async move {
                    if done {
                        return None;
                    }
                    if token.is_cancelled() {
                        return Some((Err(NetworkError::Cancelled), (inner, token, true)));
                    }
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => {
                            Some((Err(NetworkError::Cancelled), (inner, token, true)))
                        }
                        next = inner.next() => {
                            next.map(|item| (item, (inner, token, false)))
                        }
                    }
                },
            )),
        }
    }
}

pub(crate) fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
        .collect()
}

pub(crate) fn mime_type(headers: &HeaderMap) -> Option<String> {
    headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or(s).trim().to_string())
}

pub(crate) fn version_string(v: Version) -> String {
    match v {
        Version::HTTP_09 => "HTTP/0.9".to_string(),
        Version::HTTP_10 => "HTTP/1.0".to_string(),
        Version::HTTP_11 => "HTTP/1.1".to_string(),
        Version::HTTP_2 => "HTTP/2.0".to_string(),
        Version::HTTP_3 => "HTTP/3.0".to_string(),
        other => format!("{other:?}"),
    }
}
