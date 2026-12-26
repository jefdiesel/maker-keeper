//! The maker's owner API transport: HTTP POST `/`, JSON-RPC 2.0, over the
//! owner Unix-domain socket. `params` is an array holding exactly one object.
//!
//! Results are passed around as raw JSON text and decoded into typed structs,
//! so 128-bit LEZ amounts are never routed through a float.

use serde::Deserialize;
use serde_json::value::RawValue;
use std::fmt;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

/// The maker answered and refused. This is a definite outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    /// Raw JSON of `error.data`, when present.
    pub data: Option<String>,
}

/// Maker: reused id with another payload, duplicate offer id, or stale revision.
pub const CONFLICT: i64 = -32009;
/// Maker: the offer or quote is no longer usable.
pub const UNAVAILABLE: i64 = -32018;
pub const NOT_FOUND: i64 = -32004;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;

#[derive(Debug, Clone, PartialEq)]
pub enum CallError {
    /// A definite refusal from the maker.
    Rpc(RpcError),
    /// Could not connect, or the exchange broke. For a mutation the outcome is
    /// unknown: it may or may not have been applied.
    Transport(String),
    /// The maker answered with something that is not a valid JSON-RPC reply.
    Protocol(String),
}

impl CallError {
    /// True when a mutation may have been applied despite the error.
    pub fn is_ambiguous(&self) -> bool {
        !matches!(self, CallError::Rpc(_))
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CallError::Rpc(e) => write!(f, "maker refused ({}): {}", e.code, e.message),
            CallError::Transport(e) => write!(f, "transport: {e}"),
            CallError::Protocol(e) => write!(f, "protocol: {e}"),
        }
    }
}

/// One call to the maker. `param` is the JSON text of the single object that
/// goes inside `params`; the return value is the JSON text of `result`.
pub trait Transport: Send {
    fn call(&self, method: &str, param: &str) -> Result<String, CallError>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum Endpoint {
    /// The maker's owner socket. This is the real deployment path.
    Unix(PathBuf),
    /// Plain TCP. For tests and the bundled mock only: the owner API has no
    /// authentication, so never expose a real maker this way.
    Tcp(String),
}

pub struct HttpTransport {
    pub endpoint: Endpoint,
    pub timeout: Duration,
    pub max_body: usize,
}

impl HttpTransport {
    pub fn new(endpoint: Endpoint, timeout: Duration, max_body: usize) -> Self {
        Self {
            endpoint,
            timeout,
            max_body,
        }
    }
}

impl Transport for HttpTransport {
    fn call(&self, method: &str, param: &str) -> Result<String, CallError> {
        let request = build_request(method, param)?;
        let body = match &self.endpoint {
            Endpoint::Tcp(addr) => {
                use std::net::{TcpStream, ToSocketAddrs};
                let sock = addr
                    .to_socket_addrs()
                    .map_err(|e| CallError::Transport(format!("resolve {addr}: {e}")))?
                    .next()
                    .ok_or_else(|| CallError::Transport(format!("no address for {addr}")))?;
                let s = TcpStream::connect_timeout(&sock, self.timeout)
                    .map_err(|e| CallError::Transport(format!("connect {addr}: {e}")))?;
                s.set_read_timeout(Some(self.timeout)).ok();
                s.set_write_timeout(Some(self.timeout)).ok();
                exchange(s, &request, self.max_body)?
            }
            Endpoint::Unix(path) => unix_exchange(path, &request, self.timeout, self.max_body)?,
        };
        parse_response(&body)
    }
}

#[cfg(unix)]
fn unix_exchange(
    path: &std::path::Path,
    request: &str,
    timeout: Duration,
    max_body: usize,
) -> Result<String, CallError> {
    use std::os::unix::net::UnixStream;
    let s = UnixStream::connect(path)
        .map_err(|e| CallError::Transport(format!("connect {}: {e}", path.display())))?;
    s.set_read_timeout(Some(timeout)).ok();
    s.set_write_timeout(Some(timeout)).ok();
    exchange(s, request, max_body)
}

#[cfg(not(unix))]
fn unix_exchange(
    path: &std::path::Path,
    _request: &str,
    _timeout: Duration,
    _max_body: usize,
) -> Result<String, CallError> {
    Err(CallError::Transport(format!(
        "unix sockets are not available on this platform ({}); run next to the maker on Linux or macOS",
        path.display()
    )))
}

/// The JSON-RPC request body for one call.
pub fn build_request(method: &str, param: &str) -> Result<String, CallError> {
    if method.is_empty() || method.len() > 128 || !method.is_ascii() {
        return Err(CallError::Protocol(
            "method must be 1..128 ASCII characters".into(),
        ));
    }
    let raw: &RawValue = serde_json::from_str(param)
        .map_err(|e| CallError::Protocol(format!("parameter is not JSON: {e}")))?;
    if !raw.get().trim_start().starts_with('{') {
        return Err(CallError::Protocol(
            "parameter must be one JSON object".into(),
        ));
    }
    let method_json = serde_json::to_string(method).expect("string serializes");
    Ok(format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":{method_json},"params":[{}]}}"#,
        raw.get()
    ))
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(default)]
    jsonrpc: Option<String>,
    #[serde(borrow, default)]
    result: Option<&'a RawValue>,
    #[serde(borrow, default)]
    error: Option<ErrorObject<'a>>,
}

#[derive(Deserialize)]
struct ErrorObject<'a> {
    code: i64,
    message: String,
    #[serde(borrow, default)]
    data: Option<&'a RawValue>,
}

/// Splits a JSON-RPC reply into its raw `result` or its error.
pub fn parse_response(body: &str) -> Result<String, CallError> {
    let env: Envelope = serde_json::from_str(body)
        .map_err(|e| CallError::Protocol(format!("reply is not a JSON-RPC envelope: {e}")))?;
    if env.jsonrpc.as_deref() != Some("2.0") {
        return Err(CallError::Protocol("reply is not JSON-RPC 2.0".into()));
    }
    match (env.result, env.error) {
        (Some(r), None) => Ok(r.get().to_string()),
        (None, Some(e)) => Err(CallError::Rpc(RpcError {
            code: e.code,
            message: e.message,
            data: e.data.map(|d| d.get().to_string()),
        })),
        _ => Err(CallError::Protocol(
            "reply must carry exactly one of result and error".into(),
        )),
    }
}

/// One HTTP/1.1 POST and its reply body, over any byte stream.
pub fn exchange<S: Read + Write>(
    mut stream: S,
    request_body: &str,
    max_body: usize,
) -> Result<String, CallError> {
    let head = format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        request_body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(request_body.as_bytes()))
        .and_then(|_| stream.flush())
        .map_err(|e| CallError::Transport(format!("send: {e}")))?;

    let (status, body) = read_http_message(&mut stream, max_body, true)?;
    if status != 200 {
        return Err(CallError::Transport(format!("owner RPC HTTP status {status}")));
    }
    String::from_utf8(body).map_err(|_| CallError::Protocol("reply is not UTF-8".into()))
}

/// Reads one HTTP message. For a response, returns its status; for a request
/// (`is_response == false`) the status is 0. Understands `Content-Length`,
/// chunked bodies, and a body ended by the peer closing the connection.
pub fn read_http_message<S: Read>(
    stream: &mut S,
    max_body: usize,
    is_response: bool,
) -> Result<(u16, Vec<u8>), CallError> {
    const MAX_HEAD: usize = 16 * 1024;
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = find(&buf, b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return Err(CallError::Protocol("HTTP header is too large".into()));
        }
        let n = stream
            .read(&mut chunk)
            .map_err(|e| CallError::Transport(format!("receive: {e}")))?;
        if n == 0 {
            return Err(CallError::Transport(
                "connection closed before a full HTTP header".into(),
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let status = if is_response {
        first
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| CallError::Protocol(format!("bad HTTP status line: {first}")))?
    } else {
        0
    };
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if k == "content-length" {
                content_length = v.parse().ok();
            } else if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }
    let mut body = buf[head_end + 4..].to_vec();
    let limit = max_body.saturating_add(1);

    if chunked {
        // Read until the terminating zero-size chunk or the peer closes.
        loop {
            if let Some(decoded) = decode_chunked(&body) {
                if decoded.len() > max_body {
                    return Err(CallError::Protocol("reply exceeds the size limit".into()));
                }
                return Ok((status, decoded));
            }
            if body.len() > limit.saturating_mul(2) {
                return Err(CallError::Protocol("reply exceeds the size limit".into()));
            }
            let n = stream
                .read(&mut chunk)
                .map_err(|e| CallError::Transport(format!("receive: {e}")))?;
            if n == 0 {
                return Err(CallError::Transport(
                    "connection closed inside a chunked reply".into(),
                ));
            }
            body.extend_from_slice(&chunk[..n]);
        }
    }

    match content_length {
        Some(len) => {
            if len > max_body {
                return Err(CallError::Protocol("reply exceeds the size limit".into()));
            }
            while body.len() < len {
                let n = stream
                    .read(&mut chunk)
                    .map_err(|e| CallError::Transport(format!("receive: {e}")))?;
                if n == 0 {
                    return Err(CallError::Transport(
                        "connection closed before the full reply".into(),
                    ));
                }
                body.extend_from_slice(&chunk[..n]);
            }
            body.truncate(len);
        }
        None => {
            if !is_response {
                // A request without a length has no body.
                body.clear();
            } else {
                loop {
                    if body.len() > limit {
                        return Err(CallError::Protocol("reply exceeds the size limit".into()));
                    }
                    let n = stream
                        .read(&mut chunk)
                        .map_err(|e| CallError::Transport(format!("receive: {e}")))?;
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..n]);
                }
            }
        }
    }
    Ok((status, body))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Returns the decoded body once the terminating chunk has arrived.
fn decode_chunked(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        let line_end = find(&raw[pos..], b"\r\n")? + pos;
        let size_text = std::str::from_utf8(&raw[pos..line_end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        let data_start = line_end + 2;
        if size == 0 {
            return Some(out);
        }
        let data_end = data_start.checked_add(size)?;
        if raw.len() < data_end + 2 {
            return None;
        }
        out.extend_from_slice(&raw[data_start..data_end]);
        pos = data_end + 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_wraps_the_object_in_an_array() {
        let r = build_request("maker_health", "{}").unwrap();
        assert_eq!(
            r,
            r#"{"jsonrpc":"2.0","id":1,"method":"maker_health","params":[{}]}"#
        );
        assert!(build_request("maker_health", "[1]").is_err());
        assert!(build_request("", "{}").is_err());
    }

    #[test]
    fn large_integers_survive_untouched() {
        let body = r#"{"jsonrpc":"2.0","id":1,"result":{"balance_atomic_units":340282366920938463463374607431768211455}}"#;
        let raw = parse_response(body).unwrap();
        assert!(raw.contains("340282366920938463463374607431768211455"));
    }

    #[test]
    fn errors_are_definite_refusals() {
        let body = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32009,"message":"conflict","data":{"a":1}}}"#;
        match parse_response(body) {
            Err(CallError::Rpc(e)) => {
                assert_eq!(e.code, CONFLICT);
                assert_eq!(e.data.as_deref(), Some(r#"{"a":1}"#));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(parse_response(r#"{"jsonrpc":"2.0","id":1}"#).is_err());
    }

    #[test]
    fn chunked_bodies_decode() {
        let raw = b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(raw).unwrap(), b"hello world");
        assert!(decode_chunked(b"5\r\nhel").is_none());
    }
}
