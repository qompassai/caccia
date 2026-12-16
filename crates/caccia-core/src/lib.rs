//! caccia-core — framework-free client for a local SearXNG
//! instance (the P1 access layer).
//!
//! The client speaks plain HTTP/1.1 over a loopback TCP socket
//! with no dependencies beyond serde/serde_json: the instance is
//! loopback-only by design, so no TLS stack is warranted. Every
//! call carries a bounded wake-retry: the instance is
//! socket-activated and may be cold when a call arrives, so a
//! refused or reset connection is retried on a fixed poll until
//! the wake deadline. HTTP status errors are NOT retried — a
//! live instance's verdict is data, not a wake symptom.
//!
//! Results are returned as data with provenance (which engines
//! were asked, which answered, when the retrieval happened).
//! Nothing in this crate presents a result as a verified fact.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// The instance this face fronts unless configured otherwise.
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8888";

/// Engines asked when a search names none. The P0 spike
/// (2026-12-15) measured bing at 60/60 answered while google
/// (access denied), brave (rate-limited) and duckduckgo
/// (CAPTCHA wall) contributed nothing from this IP, so bing is
/// the only honest general default; callers may name others
/// explicitly and read the per-engine outcome.
pub const DEFAULT_ENGINES: &[&str] = &["bing"];

const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_QUERY_CHARS: usize = 512;
const MAX_ENGINES: usize = 8;
const MAX_RESULTS_LIMIT: u64 = 50;
const MAX_PAGE: u64 = 10;
const WAKE_DEADLINE: Duration = Duration::from_secs(45);
const WAKE_POLL: Duration = Duration::from_millis(500);
const IO_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum Error {
    InvalidArgument(String),
    Unreachable(String),
    HttpStatus(u16, String),
    Malformed(String),
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Error::InvalidArgument(_) => "invalid_argument",
            Error::Unreachable(_) => "instance_unreachable",
            Error::HttpStatus(_, _) => "instance_http_error",
            Error::Malformed(_) => "instance_malformed_response",
        }
    }
    pub fn message(&self) -> String {
        match self {
            Error::InvalidArgument(m) | Error::Unreachable(m) | Error::Malformed(m) => m.clone(),
            Error::HttpStatus(status, body) => format!("instance answered HTTP {status}: {body}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchRequest {
    pub query: String,
    pub engines: Vec<String>,
    pub categories: Option<String>,
    pub language: Option<String>,
    pub page: u64,
    pub max_results: u64,
}

impl SearchRequest {
    pub fn validate(&self) -> Result<(), Error> {
        let q = self.query.trim();
        if q.is_empty() {
            return Err(Error::InvalidArgument("query must not be empty".into()));
        }
        if q.chars().count() > MAX_QUERY_CHARS {
            return Err(Error::InvalidArgument(format!(
                "query exceeds {MAX_QUERY_CHARS} characters"
            )));
        }
        if self.engines.is_empty() || self.engines.len() > MAX_ENGINES {
            return Err(Error::InvalidArgument(format!(
                "engines must name between 1 and {MAX_ENGINES} engines"
            )));
        }
        for e in &self.engines {
            if e.is_empty()
                || e.len() > 32
                || !e
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
            {
                return Err(Error::InvalidArgument(format!(
                    "invalid engine name: {e:?} (lowercase letters, digits, '_' or '-')"
                )));
            }
        }
        if !(1..=MAX_RESULTS_LIMIT).contains(&self.max_results) {
            return Err(Error::InvalidArgument(format!(
                "max_results must be between 1 and {MAX_RESULTS_LIMIT}"
            )));
        }
        if !(1..=MAX_PAGE).contains(&self.page) {
            return Err(Error::InvalidArgument(format!(
                "page must be between 1 and {MAX_PAGE}"
            )));
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct SearchOutcome {
    pub results: Vec<Value>,
    pub unresponsive: Vec<Value>,
    pub number_of_results: Option<u64>,
    pub attempts: u32,
    pub wake_observed: bool,
}

#[derive(Debug)]
pub struct EnginesOutcome {
    pub engines: Vec<Value>,
    pub attempts: u32,
    pub wake_observed: bool,
}

#[derive(Debug)]
pub struct HealthOutcome {
    pub ok: bool,
    pub latency_ms: u128,
    pub attempts: u32,
    pub wake_observed: bool,
}

struct RawResponse {
    status: u16,
    body: Vec<u8>,
    attempts: u32,
    elapsed: Duration,
}

#[derive(Debug, Clone)]
pub struct Client {
    host: String,
    port: u16,
    base_url: String,
}

impl Client {
    /// Parse an `http://host:port` base URL (loopback HTTP only;
    /// anything else is refused rather than silently upgraded).
    pub fn from_base_url(base: &str) -> Result<Client, Error> {
        let rest = base.strip_prefix("http://").ok_or_else(|| {
            Error::InvalidArgument(format!(
                "base URL must be http://host:port (loopback only): {base}"
            ))
        })?;
        let rest = rest.trim_end_matches('/');
        let (host, port) = rest
            .rsplit_once(':')
            .ok_or_else(|| Error::InvalidArgument(format!("base URL lacks a port: {base}")))?;
        if host.is_empty() {
            return Err(Error::InvalidArgument(format!(
                "base URL lacks a host: {base}"
            )));
        }
        let port: u16 = port
            .parse()
            .map_err(|_| Error::InvalidArgument(format!("base URL port is not a number: {base}")))?;
        Ok(Client {
            host: host.to_string(),
            port,
            base_url: format!("http://{host}:{port}"),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// One HTTP GET with the wake-retry policy. Only transport
    /// failures (connect refused/reset, IO errors) are retried;
    /// an HTTP response of any status ends the call.
    fn get(&self, path: &str) -> Result<RawResponse, Error> {
        let started = Instant::now();
        let mut attempts: u32 = 0;
        loop {
            attempts += 1;
            match self.get_once(path) {
                Ok((status, body)) => {
                    return Ok(RawResponse {
                        status,
                        body,
                        attempts,
                        elapsed: started.elapsed(),
                    });
                }
                Err(e) => {
                    if started.elapsed() + WAKE_POLL >= WAKE_DEADLINE {
                        return Err(Error::Unreachable(format!(
                            "{} after {attempts} attempts over {:.1}s: {}",
                            self.base_url,
                            started.elapsed().as_secs_f32(),
                            e.message()
                        )));
                    }
                    std::thread::sleep(WAKE_POLL);
                }
            }
        }
    }

    fn get_once(&self, path: &str) -> Result<(u16, Vec<u8>), Error> {
        let mut stream = TcpStream::connect((self.host.as_str(), self.port))
            .map_err(|e| Error::Unreachable(format!("connect: {e}")))?;
        stream
            .set_read_timeout(Some(IO_TIMEOUT))
            .map_err(|e| Error::Unreachable(format!("set read timeout: {e}")))?;
        stream
            .set_write_timeout(Some(IO_TIMEOUT))
            .map_err(|e| Error::Unreachable(format!("set write timeout: {e}")))?;
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: caccia/0.1.0 (local MCP face)\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
            self.host, self.port
        );
        stream
            .write_all(request.as_bytes())
            .map_err(|e| Error::Unreachable(format!("write: {e}")))?;
        let mut raw = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        loop {
            let n = stream
                .read(&mut buf)
                .map_err(|e| Error::Unreachable(format!("read: {e}")))?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if raw.len() > MAX_BODY_BYTES + 64 * 1024 {
                return Err(Error::Malformed(format!(
                    "response exceeds the {MAX_BODY_BYTES}-byte body bound"
                )));
            }
        }
        parse_response(&raw)
    }

    fn get_json(&self, path: &str) -> Result<(Value, u32, bool), Error> {
        let raw = self.get(path)?;
        if raw.status != 200 {
            let text = String::from_utf8_lossy(&raw.body);
            let snippet: String = text.chars().take(300).collect();
            return Err(Error::HttpStatus(raw.status, snippet));
        }
        let value: Value = serde_json::from_slice(&raw.body).map_err(|e| {
            Error::Malformed(format!("instance answered non-JSON on {path}: {e}"))
        })?;
        Ok((value, raw.attempts, raw.attempts > 1))
    }

    pub fn health(&self) -> Result<HealthOutcome, Error> {
        let started = Instant::now();
        let raw = self.get("/healthz")?;
        let ok = raw.status == 200 && String::from_utf8_lossy(&raw.body).trim() == "OK";
        Ok(HealthOutcome {
            ok,
            latency_ms: started.elapsed().as_millis(),
            attempts: raw.attempts,
            wake_observed: raw.attempts > 1 || raw.elapsed >= Duration::from_secs(3),
        })
    }

    pub fn engines(&self) -> Result<EnginesOutcome, Error> {
        let (value, attempts, wake) = self.get_json("/config")?;
        let list = value
            .get("engines")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Malformed("/config carries no engines array".into()))?;
        let engines = list
            .iter()
            .map(|e| {
                json!({
                    "name": e.get("name").and_then(Value::as_str).unwrap_or(""),
                    "enabled": e.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                    "categories": e.get("categories").cloned().unwrap_or_else(|| json!([])),
                    "shortcut": e.get("shortcut").and_then(Value::as_str).unwrap_or(""),
                })
            })
            .collect();
        Ok(EnginesOutcome {
            engines,
            attempts,
            wake_observed: wake,
        })
    }

    pub fn search(&self, req: &SearchRequest) -> Result<SearchOutcome, Error> {
        req.validate()?;
        let mut path = format!(
            "/search?q={}&format=json&engines={}&pageno={}",
            percent_encode(req.query.trim()),
            req.engines
                .iter()
                .map(|e| percent_encode(e))
                .collect::<Vec<_>>()
                .join(","),
            req.page
        );
        if let Some(c) = &req.categories {
            path.push_str(&format!("&categories={}", percent_encode(c)));
        }
        if let Some(l) = &req.language {
            path.push_str(&format!("&language={}", percent_encode(l)));
        }
        let (value, attempts, wake) = self.get_json(&path)?;
        let results = value
            .get("results")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Malformed("/search carries no results array".into()))?;
        let mapped: Vec<Value> = results
            .iter()
            .take(req.max_results as usize)
            .map(|r| {
                json!({
                    "title": r.get("title").and_then(Value::as_str).unwrap_or(""),
                    "url": r.get("url").and_then(Value::as_str).unwrap_or(""),
                    "snippet": r.get("content").and_then(Value::as_str).unwrap_or(""),
                    "engine": r.get("engine").and_then(Value::as_str).unwrap_or(""),
                    "category": r.get("category").and_then(Value::as_str).unwrap_or(""),
                    "score": r.get("score").cloned().unwrap_or(Value::Null),
                    "published_date": r.get("publishedDate").and_then(Value::as_str),
                })
            })
            .collect();
        let unresponsive = value
            .get("unresponsive_engines")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|entry| {
                        let parts = entry.as_array()?;
                        let engine = parts.first()?.as_str()?;
                        let reason = parts
                            .get(1)
                            .and_then(Value::as_str)
                            .unwrap_or("unresponsive")
                            .to_string();
                        Some(json!({"engine": engine, "reason": reason}))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(SearchOutcome {
            results: mapped,
            unresponsive,
            number_of_results: value.get("number_of_results").and_then(Value::as_u64),
            attempts,
            wake_observed: wake,
        })
    }
}

/// Split a raw HTTP/1.1 response into status + body, decoding a
/// chunked transfer body when present. Pure and bounded.
fn parse_response(raw: &[u8]) -> Result<(u16, Vec<u8>), Error> {
    let split = find_subslice(raw, b"\r\n\r\n")
        .ok_or_else(|| Error::Malformed("response has no header terminator".into()))?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| Error::Malformed(format!("unparseable status line: {status_line}")))?;
    let chunked = lines.any(|l| {
        let lower = l.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    let body_bytes = &raw[split + 4..];
    if !chunked {
        if body_bytes.len() > MAX_BODY_BYTES {
            return Err(Error::Malformed("body exceeds bound".into()));
        }
        return Ok((status, body_bytes.to_vec()));
    }
    let mut out = Vec::new();
    let mut rest = body_bytes;
    loop {
        let line_end = find_subslice(rest, b"\r\n")
            .ok_or_else(|| Error::Malformed("chunked body: missing chunk size line".into()))?;
        let size_text = String::from_utf8_lossy(&rest[..line_end]).to_string();
        let size = usize::from_str_radix(size_text.trim().split(';').next().unwrap_or(""), 16)
            .map_err(|_| Error::Malformed(format!("chunked body: bad chunk size {size_text:?}")))?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            break;
        }
        if rest.len() < size + 2 {
            return Err(Error::Malformed("chunked body: truncated chunk".into()));
        }
        out.extend_from_slice(&rest[..size]);
        if out.len() > MAX_BODY_BYTES {
            return Err(Error::Malformed("body exceeds bound".into()));
        }
        rest = &rest[size + 2..];
    }
    Ok((status, out))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|w| w == needle)
}

/// Percent-encode a query component: unreserved characters pass,
/// everything else becomes %XX of its UTF-8 bytes.
pub fn percent_encode(s: &str) -> String {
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

/// RFC 3339 (UTC) for a Unix timestamp — civil conversion with
/// no date crate.
pub fn rfc3339(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs = unix_secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    rfc3339(secs)
}

/// The provenance block every tool answer carries: results are
/// unverified data from the named engines, retrieved at a named
/// time from the named local instance.
pub fn provenance(client: &Client, attempts: u32, wake_observed: bool) -> Value {
    json!({
        "source": "local-searxng",
        "instance": client.base_url(),
        "retrieved_at": now_rfc3339(),
        "attempts": attempts,
        "wake_observed": wake_observed,
        "note": "Results are unverified data returned by the named engines via the local SearXNG access layer; the tool reports what the engines answered, not what is true.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_encoding_escapes_query_syntax() {
        assert_eq!(percent_encode("a b&c=d"), "a%20b%26c%3Dd");
        assert_eq!(percent_encode("plain-1_2.3~"), "plain-1_2.3~");
        assert_eq!(percent_encode("café"), "caf%C3%A9");
    }

    #[test]
    fn rfc3339_known_instants() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(rfc3339(1_767_225_600), "2026-01-01T00:00:00Z");
    }

    #[test]
    fn base_url_parsing() {
        let c = Client::from_base_url("http://127.0.0.1:8888").expect("valid");
        assert_eq!(c.port, 8888);
        assert!(Client::from_base_url("https://127.0.0.1:8888").is_err());
        assert!(Client::from_base_url("http://127.0.0.1").is_err());
    }

    #[test]
    fn plain_and_chunked_responses_parse() {
        let (status, body) = parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK")
            .expect("plain");
        assert_eq!(status, 200);
        assert_eq!(body, b"OK");
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        let (status, body) = parse_response(raw).expect("chunked");
        assert_eq!(status, 200);
        assert_eq!(body, b"Wikipedia");
    }

    #[test]
    fn search_request_validation() {
        let base = SearchRequest {
            query: "rust".into(),
            engines: vec!["bing".into()],
            categories: None,
            language: None,
            page: 1,
            max_results: 10,
        };
        assert!(base.validate().is_ok());
        let mut bad = base.clone();
        bad.query = "  ".into();
        assert!(matches!(
            bad.validate(),
            Err(Error::InvalidArgument(_))
        ));
        let mut bad = base.clone();
        bad.engines = vec!["Bing!".into()];
        assert!(matches!(
            bad.validate(),
            Err(Error::InvalidArgument(_))
        ));
        let mut bad = base.clone();
        bad.max_results = 0;
        assert!(matches!(
            bad.validate(),
            Err(Error::InvalidArgument(_))
        ));
    }
}
