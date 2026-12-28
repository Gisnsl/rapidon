//! Structured errors for the network layer.

use thiserror::Error;

/// Coarse classification of a [`NetworkError`], for callers that want to
/// match on the failure kind without depending on reqwest types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    InvalidUrl,
    InvalidHeader,
    InvalidProxy,
    CookiesDisabled,
    Timeout,
    Connect,
    Redirect,
    Body,
    Decode,
    Json,
    Request,
    Cancelled,
    Dns,
    Proxy,
    WebSocket,
    Tls,
    Unsupported,
    Other,
}

#[derive(Debug, Error)]
pub enum NetworkError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),

    #[error("invalid header {name:?}: {reason}")]
    InvalidHeader { name: String, reason: String },

    #[error("invalid proxy configuration: {0}")]
    InvalidProxy(String),

    #[error("cookies are disabled for this client")]
    CookiesDisabled,

    #[error("request timed out: {source}")]
    Timeout {
        #[source]
        source: reqwest::Error,
    },

    #[error("connection failed: {source}")]
    Connect {
        #[source]
        source: reqwest::Error,
    },

    #[error("redirect policy violated: {source}")]
    Redirect {
        #[source]
        source: reqwest::Error,
    },

    #[error("failed reading response body: {source}")]
    Body {
        #[source]
        source: reqwest::Error,
    },

    #[error("failed decoding response body: {source}")]
    Decode {
        #[source]
        source: reqwest::Error,
    },

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("request failed: {source}")]
    Request {
        #[source]
        source: reqwest::Error,
    },

    #[error("invalid request: {0}")]
    InvalidRequest(String),

    /// The request was cancelled via its `CancellationToken`.
    #[error("request cancelled")]
    Cancelled,

    #[error("DNS resolution failed: {0}")]
    Dns(String),

    /// Proxy tunnel/protocol failure. A configured proxy failing is
    /// always this error — never a silent direct connection.
    #[error("proxy error: {0}")]
    Proxy(String),

    #[error("WebSocket error: {0}")]
    WebSocket(String),

    #[error("TLS error: {0}")]
    Tls(String),

    /// Explicitly requested but not available in this build (e.g.
    /// HTTP/3 without the `http3` cargo feature). Reported, never
    /// silently downgraded.
    #[error("unsupported: {0}")]
    Unsupported(String),

    #[error("network error: {source}")]
    Other {
        #[source]
        source: reqwest::Error,
    },
}

impl NetworkError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            NetworkError::InvalidUrl(_) => ErrorKind::InvalidUrl,
            NetworkError::InvalidHeader { .. } => ErrorKind::InvalidHeader,
            NetworkError::InvalidProxy(_) => ErrorKind::InvalidProxy,
            NetworkError::CookiesDisabled => ErrorKind::Other,
            NetworkError::Timeout { .. } => ErrorKind::Timeout,
            NetworkError::Connect { .. } => ErrorKind::Connect,
            NetworkError::Redirect { .. } => ErrorKind::Redirect,
            NetworkError::Body { .. } => ErrorKind::Body,
            NetworkError::Decode { .. } => ErrorKind::Decode,
            NetworkError::Json(_) => ErrorKind::Json,
            NetworkError::Request { .. } => ErrorKind::Request,
            NetworkError::InvalidRequest(_) => ErrorKind::Request,
            NetworkError::Cancelled => ErrorKind::Cancelled,
            NetworkError::Dns(_) => ErrorKind::Dns,
            NetworkError::Proxy(_) => ErrorKind::Proxy,
            NetworkError::WebSocket(_) => ErrorKind::WebSocket,
            NetworkError::Tls(_) => ErrorKind::Tls,
            NetworkError::Unsupported(_) => ErrorKind::Unsupported,
            NetworkError::Other { .. } => ErrorKind::Other,
        }
    }

    pub fn is_timeout(&self) -> bool {
        matches!(self, NetworkError::Timeout { .. })
    }

    pub fn is_connect(&self) -> bool {
        matches!(self, NetworkError::Connect { .. })
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, NetworkError::Cancelled)
    }
}

impl From<reqwest::Error> for NetworkError {
    fn from(source: reqwest::Error) -> Self {
        if source.is_timeout() {
            NetworkError::Timeout { source }
        } else if source.is_connect() {
            NetworkError::Connect { source }
        } else if source.is_redirect() {
            NetworkError::Redirect { source }
        } else if source.is_body() {
            NetworkError::Body { source }
        } else if source.is_decode() {
            NetworkError::Decode { source }
        } else if source.is_request() || source.is_builder() {
            NetworkError::Request { source }
        } else {
            NetworkError::Other { source }
        }
    }
}

pub type Result<T> = std::result::Result<T, NetworkError>;
