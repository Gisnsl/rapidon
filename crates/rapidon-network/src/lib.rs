//! RAPIDON network layer: async HTTP client.
//!
//! Built on reqwest + rustls (see README for the hyper-vs-reqwest
//! comparison and rationale). Provides GET/POST/..., custom headers,
//! JSON, multipart forms, cookie jar, configurable redirects,
//! gzip/brotli/deflate, timeouts, explicit cancellation tokens,
//! connection pooling/keep-alive, TTL DNS caching, TLS session reuse
//! (rustls resumption, proven against a local TLS origin in the
//! integration tests), HTTP/HTTPS-CONNECT/SOCKS5 proxies with auth,
//! proxy health checks and no silent direct fallback, streaming
//! bodies, HTTP/2, optional HTTP/3 (cargo feature `http3`, off by
//! default — see `docs/round5-d.md` for the measured decision), a
//! WebSocket client that tunnels through the same proxies, and an
//! [`ExchangeObserver`] hook that `rapidon-capture` uses to record
//! HTTP-mode traffic for HAR export.

pub mod cancel;
pub mod client;
pub mod dns;
pub mod error;
pub mod multipart;
pub mod observer;
pub mod proxy;
mod tls;
pub mod websocket;

pub use cancel::CancellationToken;
pub use client::{ClientConfig, NetworkClient, ProxyConfig, RequestBuilder, Response};
pub use dns::{
    CachingDnsResolver, DnsCacheConfig, DnsCacheStats, DnsResolver, GaiDnsResolver,
    StaticDnsResolver,
};
pub use error::{ErrorKind, NetworkError, Result};
pub use multipart::MultipartForm;
pub use observer::{ExchangeObserver, ExchangeRecord, RecordedRequest, RecordedResponse};
pub use proxy::{check_proxy_health, ProxyHealth, ProxyHealthStage};
pub use websocket::{WebSocketConnection, WsConnectOptions, WsMessage};

pub use reqwest::cookie::Jar;
pub use reqwest::{header, Method, StatusCode, Url, Version};
