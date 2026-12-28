//! URL / domain / method / status / resource-type filters.
//!
//! The same filter type is used at record time (an exchange that does
//! not match is never stored) and at query/export time.
//!
//! [`CaptureFilter::matches`] is the request-side check (method, domain,
//! URL) kept for producers that only know the request. The full check
//! is [`CaptureFilter::matches_full`] /
//! [`CaptureFilter::matches_exchange`], which also applies the status,
//! resource-type and error criteria. `CaptureStore::record*` and
//! `CaptureStore::query` always use the full check.

use serde::{Deserialize, Serialize};

use crate::{CapturedExchange, ResourceType};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CaptureFilter {
    /// If non-empty, only these domains (exact host or any subdomain)
    /// are captured.
    #[serde(default)]
    pub include_domains: Vec<String>,
    /// These domains (exact host or any subdomain) are never captured.
    #[serde(default)]
    pub exclude_domains: Vec<String>,
    /// If non-empty, the URL must contain at least one of these.
    #[serde(default)]
    pub include_url_contains: Vec<String>,
    /// URLs containing any of these are never captured.
    #[serde(default)]
    pub exclude_url_contains: Vec<String>,
    /// If non-empty, only these HTTP methods (case-insensitive).
    #[serde(default)]
    pub methods: Vec<String>,
    /// If non-empty, only exchanges whose response status is one of
    /// these exact codes. Failed exchanges (no response) never match
    /// a status filter.
    #[serde(default)]
    pub status_codes: Vec<u16>,
    /// If non-empty, only exchanges whose response status class
    /// (`status / 100`, e.g. `2` for 2xx) is listed.
    #[serde(default)]
    pub status_classes: Vec<u8>,
    /// Response statuses that are never captured.
    #[serde(default)]
    pub exclude_status_codes: Vec<u16>,
    /// If non-empty, only these resource types (case-insensitive,
    /// e.g. `"document"`, `"script"`, `"xhr"`; see [`ResourceType`]).
    /// Exchanges whose resource type is unknown (the producer did not
    /// supply one) never match an include list.
    #[serde(default)]
    pub resource_types: Vec<String>,
    /// Resource types that are never captured. Unknown-type exchanges
    /// are not excluded by this list.
    #[serde(default)]
    pub exclude_resource_types: Vec<String>,
    /// Only failed exchanges (no response / transport error). When
    /// set, the status criteria are ignored (a failed exchange has no
    /// status to match); domain/method/URL/resource-type criteria
    /// still apply.
    #[serde(default)]
    pub only_errors: bool,
}

impl CaptureFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn include_domain(mut self, domain: impl Into<String>) -> Self {
        self.include_domains.push(domain.into());
        self
    }

    pub fn exclude_domain(mut self, domain: impl Into<String>) -> Self {
        self.exclude_domains.push(domain.into());
        self
    }

    pub fn method(mut self, method: impl Into<String>) -> Self {
        self.methods.push(method.into());
        self
    }

    pub fn status_code(mut self, status: u16) -> Self {
        self.status_codes.push(status);
        self
    }

    pub fn status_class(mut self, class: u8) -> Self {
        self.status_classes.push(class);
        self
    }

    pub fn exclude_status_code(mut self, status: u16) -> Self {
        self.exclude_status_codes.push(status);
        self
    }

    pub fn resource_type(mut self, resource_type: ResourceType) -> Self {
        self.resource_types
            .push(resource_type.as_str().to_ascii_lowercase());
        self
    }

    pub fn exclude_resource_type(mut self, resource_type: ResourceType) -> Self {
        self.exclude_resource_types
            .push(resource_type.as_str().to_ascii_lowercase());
        self
    }

    pub fn only_errors(mut self, only: bool) -> Self {
        self.only_errors = only;
        self
    }

    /// Request-side criteria only: method, domain, URL substring.
    /// Status / resource-type / error criteria are NOT applied here;
    /// use [`Self::matches_full`] when those are known.
    pub fn matches(&self, method: &str, url: &str) -> bool {
        if !self.methods.is_empty()
            && !self
                .methods
                .iter()
                .any(|m| m.eq_ignore_ascii_case(method))
        {
            return false;
        }
        let host = host_of(url).unwrap_or_default();
        if !self.include_domains.is_empty()
            && !self
                .include_domains
                .iter()
                .any(|d| domain_matches(&host, d))
        {
            return false;
        }
        if self
            .exclude_domains
            .iter()
            .any(|d| domain_matches(&host, d))
        {
            return false;
        }
        if !self.include_url_contains.is_empty()
            && !self.include_url_contains.iter().any(|s| url.contains(s))
        {
            return false;
        }
        if self.exclude_url_contains.iter().any(|s| url.contains(s)) {
            return false;
        }
        true
    }

    /// Full criteria. `status` is `None` for a failed exchange;
    /// `resource_type` is `None` when the producer did not supply one;
    /// `failed` marks a transport-level failure.
    pub fn matches_full(
        &self,
        method: &str,
        url: &str,
        status: Option<u16>,
        resource_type: Option<ResourceType>,
        failed: bool,
    ) -> bool {
        if !self.matches(method, url) {
            return false;
        }
        if !self.resource_types.is_empty() {
            match resource_type {
                Some(rt)
                    if self
                        .resource_types
                        .iter()
                        .any(|t| ResourceType::parse(t) == Some(rt)) => {}
                _ => return false,
            }
        }
        if let Some(rt) = resource_type {
            if self
                .exclude_resource_types
                .iter()
                .any(|t| ResourceType::parse(t) == Some(rt))
            {
                return false;
            }
        }
        if self.only_errors {
            return failed;
        }
        if !self.status_codes.is_empty() || !self.status_classes.is_empty() {
            match status {
                Some(s)
                    if (self.status_codes.is_empty() || self.status_codes.contains(&s))
                        && (self.status_classes.is_empty()
                            || self.status_classes.contains(&((s / 100) as u8))) => {}
                _ => return false,
            }
        }
        if let Some(s) = status {
            if self.exclude_status_codes.contains(&s) {
                return false;
            }
        }
        true
    }

    pub fn matches_exchange(&self, e: &CapturedExchange) -> bool {
        self.matches_full(
            &e.request.method,
            &e.request.url,
            e.response.as_ref().map(|r| r.status),
            e.resource_type,
            e.response.is_none() || e.error.is_some(),
        )
    }
}

fn domain_matches(host: &str, domain: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let domain = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// Extract the host from a URL without pulling in a URL parser
/// dependency: scheme://[user[:pass]@]host[:port]/...
pub fn host_of(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    if let Some(stripped) = host_port.strip_prefix('[') {
        // IPv6 literal
        let end = stripped.find(']')?;
        return Some(stripped[..end].to_string());
    }
    Some(host_port.split(':').next()?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_extraction() {
        assert_eq!(host_of("http://127.0.0.1:8080/a?b=c").unwrap(), "127.0.0.1");
        assert_eq!(
            host_of("https://user:pass@sub.example.com/x").unwrap(),
            "sub.example.com"
        );
        assert_eq!(host_of("http://[::1]:9000/").unwrap(), "::1");
    }

    #[test]
    fn domain_and_url_filters() {
        let f = CaptureFilter::new().include_domain("example.com");
        assert!(f.matches("GET", "https://example.com/a"));
        assert!(f.matches("GET", "https://api.example.com/a"));
        assert!(!f.matches("GET", "https://notexample.com/a"));
        assert!(!f.matches("GET", "https://other.org/a"));

        let f = CaptureFilter::new().exclude_domain("ads.example.com");
        assert!(f.matches("GET", "https://example.com/"));
        assert!(!f.matches("GET", "https://ads.example.com/banner"));

        let mut f = CaptureFilter::new();
        f.include_url_contains.push("/api/".to_string());
        f.methods.push("POST".to_string());
        assert!(f.matches("POST", "https://x.test/api/items"));
        assert!(!f.matches("GET", "https://x.test/api/items"));
        assert!(!f.matches("POST", "https://x.test/page"));
    }

    #[test]
    fn status_filters() {
        let f = CaptureFilter::new().status_code(201).status_code(404);
        assert!(f.matches_full("POST", "https://x.test/", Some(201), None, false));
        assert!(f.matches_full("GET", "https://x.test/", Some(404), None, false));
        assert!(!f.matches_full("GET", "https://x.test/", Some(200), None, false));
        // Failed exchanges have no status and never match a status filter.
        assert!(!f.matches_full("GET", "https://x.test/", None, None, true));

        let f = CaptureFilter::new().status_class(5);
        assert!(f.matches_full("GET", "https://x.test/", Some(503), None, false));
        assert!(!f.matches_full("GET", "https://x.test/", Some(404), None, false));

        // Exact code AND class both apply when both are set.
        let f = CaptureFilter::new().status_code(404).status_class(5);
        assert!(!f.matches_full("GET", "https://x.test/", Some(404), None, false));

        let f = CaptureFilter::new().exclude_status_code(304);
        assert!(!f.matches_full("GET", "https://x.test/", Some(304), None, false));
        assert!(f.matches_full("GET", "https://x.test/", Some(200), None, false));
        assert!(f.matches_full("GET", "https://x.test/", None, None, true));
    }

    #[test]
    fn resource_type_filters() {
        let f = CaptureFilter::new()
            .resource_type(ResourceType::Xhr)
            .resource_type(ResourceType::Fetch);
        assert!(f.matches_full(
            "GET",
            "https://x.test/api",
            Some(200),
            Some(ResourceType::Fetch),
            false
        ));
        assert!(!f.matches_full(
            "GET",
            "https://x.test/",
            Some(200),
            Some(ResourceType::Document),
            false
        ));
        // Unknown type never matches an include list.
        assert!(!f.matches_full("GET", "https://x.test/api", Some(200), None, false));

        let f = CaptureFilter::new().exclude_resource_type(ResourceType::Image);
        assert!(!f.matches_full(
            "GET",
            "https://x.test/a.png",
            Some(200),
            Some(ResourceType::Image),
            false
        ));
        // Unknown type is not excluded.
        assert!(f.matches_full("GET", "https://x.test/a.png", Some(200), None, false));
    }

    #[test]
    fn only_errors_filter() {
        let f = CaptureFilter::new().only_errors(true);
        assert!(f.matches_full("GET", "https://x.test/", None, None, true));
        assert!(!f.matches_full("GET", "https://x.test/", Some(500), None, false));
    }

    #[test]
    fn old_filter_json_still_deserializes() {
        // Filter JSON written before the status/resource-type fields
        // existed must still load (serde defaults).
        let f: CaptureFilter = serde_json::from_str(
            r#"{"include_domains":["example.com"],"exclude_domains":[],
                "include_url_contains":[],"exclude_url_contains":[],"methods":["GET"]}"#,
        )
        .unwrap();
        assert!(f.matches("GET", "https://example.com/"));
        assert!(f.status_codes.is_empty());
        assert!(!f.only_errors);
    }
}
