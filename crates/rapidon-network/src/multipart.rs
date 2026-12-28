//! `multipart/form-data` encoding (spec §4 "Multipart").
//!
//! Hand-rolled encoder: no extra dependency, and because the body is
//! materialized as [`Bytes`] the capture observer records the exact
//! bytes sent (a streaming form body could not be recorded or
//! replayed). Attach with `RequestBuilder::multipart`.
//!
//! ```no_run
//! use rapidon_network::{MultipartForm, NetworkClient};
//! # async fn demo(client: &NetworkClient) -> Result<(), Box<dyn std::error::Error>> {
//! let form = MultipartForm::new()
//!     .text("title", "hello")
//!     .file_bytes("upload", "note.txt", "text/plain", b"file body".to_vec());
//! let resp = client.post("https://example.com/upload").multipart(form).send().await?;
//! # Ok(())
//! # }
//! ```

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;

#[derive(Debug, Clone)]
struct Part {
    name: String,
    filename: Option<String>,
    content_type: Option<String>,
    data: Bytes,
}

/// An ordered `multipart/form-data` body under construction.
#[derive(Debug, Clone, Default)]
pub struct MultipartForm {
    parts: Vec<Part>,
    boundary: Option<String>,
}

impl MultipartForm {
    pub fn new() -> Self {
        Self::default()
    }

    /// Plain text field (no filename, no explicit content type).
    pub fn text(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.parts.push(Part {
            name: name.into(),
            filename: None,
            content_type: None,
            data: Bytes::from(value.into()),
        });
        self
    }

    /// Binary field without a filename.
    pub fn bytes(
        mut self,
        name: impl Into<String>,
        content_type: impl Into<String>,
        data: impl Into<Bytes>,
    ) -> Self {
        self.parts.push(Part {
            name: name.into(),
            filename: None,
            content_type: Some(content_type.into()),
            data: data.into(),
        });
        self
    }

    /// File field from in-memory bytes.
    pub fn file_bytes(
        mut self,
        name: impl Into<String>,
        filename: impl Into<String>,
        content_type: impl Into<String>,
        data: impl Into<Bytes>,
    ) -> Self {
        self.parts.push(Part {
            name: name.into(),
            filename: Some(filename.into()),
            content_type: Some(content_type.into()),
            data: data.into(),
        });
        self
    }

    /// File field read from disk. The filename sent is the path's
    /// final component; the content type is guessed from the
    /// extension (small built-in table, `application/octet-stream`
    /// otherwise). The file is read fully into memory — see the
    /// module docs for why.
    pub fn file(mut self, name: impl Into<String>, path: impl AsRef<Path>) -> std::io::Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path)?;
        let filename = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_string());
        self.parts.push(Part {
            name: name.into(),
            filename: Some(filename),
            content_type: Some(guess_content_type(path).to_string()),
            data: Bytes::from(data),
        });
        Ok(self)
    }

    /// Pin the boundary instead of generating one (tests, golden
    /// files). Must be 1–70 chars of the RFC 2046 boundary set; an
    /// invalid boundary is reported by `encode`/request send, and a
    /// boundary occurring inside a part body is an error rather than
    /// silently producing a corrupt body.
    pub fn boundary(mut self, boundary: impl Into<String>) -> Self {
        self.boundary = Some(boundary.into());
        self
    }

    pub fn part_count(&self) -> usize {
        self.parts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// Encode to `(content_type_header, body)`.
    pub fn encode(&self) -> Result<(String, Bytes), String> {
        let boundary = match &self.boundary {
            Some(b) => {
                validate_boundary(b)?;
                if self
                    .parts
                    .iter()
                    .any(|p| contains(&p.data, b.as_bytes()))
                {
                    return Err(format!(
                        "multipart boundary {b:?} occurs inside a part body"
                    ));
                }
                b.clone()
            }
            None => {
                // Regenerate until the boundary cannot be confused
                // with part content (astronomically unlikely, but the
                // check is free).
                loop {
                    let b = generate_boundary();
                    if !self
                        .parts
                        .iter()
                        .any(|p| contains(&p.data, b.as_bytes()))
                    {
                        break b;
                    }
                }
            }
        };
        let mut out = Vec::new();
        for part in &self.parts {
            out.extend_from_slice(b"--");
            out.extend_from_slice(boundary.as_bytes());
            out.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
            out.extend_from_slice(escape_disposition_value(&part.name).as_bytes());
            out.push(b'"');
            if let Some(filename) = &part.filename {
                out.extend_from_slice(b"; filename=\"");
                out.extend_from_slice(escape_disposition_value(filename).as_bytes());
                out.push(b'"');
            }
            out.extend_from_slice(b"\r\n");
            if let Some(ct) = &part.content_type {
                out.extend_from_slice(b"Content-Type: ");
                // A content type must never break out of its header.
                out.extend_from_slice(ct.replace(['\r', '\n'], "").as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            out.extend_from_slice(b"\r\n");
            out.extend_from_slice(&part.data);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"--\r\n");
        Ok((
            format!("multipart/form-data; boundary={boundary}"),
            Bytes::from(out),
        ))
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn validate_boundary(b: &str) -> Result<(), String> {
    if b.is_empty() || b.len() > 70 {
        return Err(format!(
            "multipart boundary must be 1-70 characters, got {}",
            b.len()
        ));
    }
    // RFC 2046 bchars: DIGIT / ALPHA / ' ( ) + _ , - . / : = ? and
    // space (not trailing).
    let ok = b.bytes().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                b'\'' | b'(' | b')' | b'+' | b'_' | b',' | b'-' | b'.' | b'/' | b':' | b'='
                    | b'?' | b' '
            )
    }) && !b.ends_with(' ');
    if !ok {
        return Err(format!("invalid multipart boundary {b:?}"));
    }
    Ok(())
}

fn generate_boundary() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "----rapidon-{:x}-{:x}-{:x}",
        std::process::id(),
        nanos,
        n
    )
}

/// Quote a `name`/`filename` disposition value: CR/LF are stripped
/// (header injection), `"` and `\` are backslash-escaped, matching
/// what browsers and common parsers accept.
fn escape_disposition_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\r' | '\n' => {}
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

fn guess_content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("txt") => "text/plain",
        Some("html") | Some("htm") => "text/html",
        Some("css") => "text/css",
        Some("js") | Some("mjs") => "text/javascript",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        Some("mp3") => "audio/mpeg",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_text_and_file_parts() {
        let form = MultipartForm::new()
            .boundary("AaB03x")
            .text("title", "hello world")
            .file_bytes("upload", "note.txt", "text/plain", b"file body".to_vec());
        let (ct, body) = form.encode().unwrap();
        assert_eq!(ct, "multipart/form-data; boundary=AaB03x");
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert_eq!(
            text,
            "--AaB03x\r\n\
             Content-Disposition: form-data; name=\"title\"\r\n\
             \r\n\
             hello world\r\n\
             --AaB03x\r\n\
             Content-Disposition: form-data; name=\"upload\"; filename=\"note.txt\"\r\n\
             Content-Type: text/plain\r\n\
             \r\n\
             file body\r\n\
             --AaB03x--\r\n"
        );
    }

    #[test]
    fn escapes_names_and_rejects_boundary_in_body() {
        let form = MultipartForm::new()
            .boundary("B")
            .text("a\"b\r\nInjected: x", "v");
        let (_, body) = form.encode().unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("name=\"a\\\"bInjected: x\""), "{text}");
        assert!(!text.contains("\r\nInjected"));

        let bad = MultipartForm::new().boundary("B").text("x", "has B inside");
        assert!(bad.encode().is_err());
        let invalid = MultipartForm::new().boundary("bad\r\nboundary");
        assert!(invalid.encode().is_err());
    }

    #[test]
    fn generated_boundary_is_valid_and_unique() {
        let a = MultipartForm::new().text("x", "1").encode().unwrap().0;
        let b = MultipartForm::new().text("x", "1").encode().unwrap().0;
        assert_ne!(a, b);
        assert!(a.starts_with("multipart/form-data; boundary=----rapidon-"));
    }
}
