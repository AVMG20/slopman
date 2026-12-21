//! Blocking HTTP execution (ureq). Call `execute` from a background thread/executor.
use crate::models::*;
use crate::vars::substitute;
use anyhow::{Result, anyhow, bail};
use base64::Engine as _;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Handle for aborting an in-flight [`execute_cancellable`] call from another thread.
///
/// Calling [`CancelToken::cancel`] shuts down the underlying `ureq::Agent`'s active sockets so a
/// blocked read, write, or TLS handshake returns immediately instead of waiting for the timeout.
#[derive(Clone, Default)]
pub struct CancelToken {
    inner: Arc<Mutex<CancelState>>,
}

#[derive(Default)]
struct CancelState {
    cancelled: bool,
    agent: Option<ureq::Agent>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Aborts the associated request (if running) or prevents it from starting.
    pub fn cancel(&self) {
        let agent = {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.cancelled = true;
            state.agent.take()
        };
        if let Some(agent) = agent {
            agent.shutdown();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancelled
    }

    fn attach(&self, agent: ureq::Agent) -> bool {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if state.cancelled {
            drop(state);
            agent.shutdown();
            return false;
        }
        state.agent = Some(agent);
        true
    }
}

pub const MAX_BODY_BYTES: usize = 20 * 1024 * 1024;

/// Default `User-Agent` sent when the request does not set one.
pub const USER_AGENT: &str = concat!("slopman/", env!("CARGO_PKG_VERSION"));

/// A fully resolved request, ready to send (variables substituted, auth applied).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreparedRequest {
    pub method: Method,
    /// Final URL including enabled query params (url-encoded).
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<PreparedBody>,
}

/// A request body. Files are only read in `execute` (off the UI thread), so `prepare` and
/// `to_curl` stay cheap even for large uploads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreparedBody {
    Bytes(Vec<u8>),
    /// Raw contents of a file.
    File(PathBuf),
    /// multipart/form-data; `boundary` matches the Content-Type header.
    Multipart { boundary: String, parts: Vec<MultipartPart> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultipartPart {
    pub name: String,
    pub value: PartValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartValue {
    Text(String),
    File(PathBuf),
}

impl PreparedBody {
    /// The inline bytes (None for file and multipart bodies).
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            PreparedBody::Bytes(b) => Some(b),
            _ => None,
        }
    }

    /// The bytes to send; reads files from disk.
    pub fn load(&self) -> Result<Vec<u8>> {
        match self {
            PreparedBody::Bytes(b) => Ok(b.clone()),
            PreparedBody::File(path) => read_file(path),
            PreparedBody::Multipart { boundary, parts } => {
                let mut out = Vec::new();
                for part in parts {
                    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
                    let name = header_quote(&part.name);
                    match &part.value {
                        PartValue::Text(text) => {
                            out.extend_from_slice(
                                format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
                            );
                            out.extend_from_slice(text.as_bytes());
                        }
                        PartValue::File(path) => {
                            let filename = path
                                .file_name()
                                .map(|f| f.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            out.extend_from_slice(
                                format!(
                                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                                    header_quote(&filename),
                                    mime_for_path(path)
                                )
                                .as_bytes(),
                            );
                            out.extend_from_slice(&read_file(path)?);
                        }
                    }
                    out.extend_from_slice(b"\r\n");
                }
                out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
                Ok(out)
            }
        }
    }
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| anyhow!("Could not read file {}: {e}", path.display()))
}

fn open_file(path: &Path) -> Result<(std::fs::File, Option<u64>)> {
    let file =
        std::fs::File::open(path).map_err(|e| anyhow!("Could not read file {}: {e}", path.display()))?;
    let len = file
        .metadata()
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len());
    Ok((file, len))
}

enum StreamChunk {
    Bytes(std::io::Cursor<Vec<u8>>),
    File(std::io::Take<std::fs::File>),
    FileUnbounded(std::fs::File),
}

impl Read for StreamChunk {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            StreamChunk::Bytes(c) => c.read(buf),
            StreamChunk::File(f) => f.read(buf),
            StreamChunk::FileUnbounded(f) => f.read(buf),
        }
    }
}

/// Streams a multipart/form-data body without loading attached files into RAM.
struct MultipartReader {
    chunks: std::collections::VecDeque<StreamChunk>,
}

impl Read for MultipartReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while let Some(front) = self.chunks.front_mut() {
            let n = front.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            self.chunks.pop_front();
        }
        Ok(0)
    }
}

impl PreparedBody {
    /// Opens a streaming reader for `execute` so large file/multipart uploads stay O(1) in RAM.
    /// Returns `(SendBody, Option<content_length>)`.
    fn open_stream(&self) -> Result<(ureq::SendBody<'static>, Option<u64>)> {
        match self {
            PreparedBody::Bytes(b) => Ok((
                ureq::SendBody::from_owned_reader(std::io::Cursor::new(b.clone())),
                Some(b.len() as u64),
            )),
            PreparedBody::File(path) => {
                let (file, len) = open_file(path)?;
                let body = match len {
                    Some(n) => ureq::SendBody::from_owned_reader(file.take(n)),
                    None => ureq::SendBody::from_owned_reader(file),
                };
                Ok((body, len))
            }
            PreparedBody::Multipart { boundary, parts } => {
                let mut chunks = std::collections::VecDeque::new();
                let mut total: Option<u64> = Some(0);
                let mut pending = Vec::new();
                for part in parts {
                    pending.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
                    let name = header_quote(&part.name);
                    match &part.value {
                        PartValue::Text(text) => {
                            pending.extend_from_slice(
                                format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n")
                                    .as_bytes(),
                            );
                            pending.extend_from_slice(text.as_bytes());
                        }
                        PartValue::File(path) => {
                            let filename = path
                                .file_name()
                                .map(|f| f.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            pending.extend_from_slice(
                                format!(
                                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                                    header_quote(&filename),
                                    mime_for_path(path)
                                )
                                .as_bytes(),
                            );
                            let (file, len) = open_file(path)?;
                            if !pending.is_empty() {
                                let bytes = std::mem::take(&mut pending);
                                total = total.and_then(|t| t.checked_add(bytes.len() as u64));
                                chunks.push_back(StreamChunk::Bytes(std::io::Cursor::new(bytes)));
                            }
                            match len {
                                Some(n) => {
                                    total = total.and_then(|t| t.checked_add(n));
                                    chunks.push_back(StreamChunk::File(file.take(n)));
                                }
                                None => {
                                    total = None;
                                    chunks.push_back(StreamChunk::FileUnbounded(file));
                                }
                            }
                        }
                    }
                    pending.extend_from_slice(b"\r\n");
                }
                pending.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
                if !pending.is_empty() {
                    total = total.and_then(|t| t.checked_add(pending.len() as u64));
                    chunks.push_back(StreamChunk::Bytes(std::io::Cursor::new(pending)));
                }
                Ok((
                    ureq::SendBody::from_owned_reader(MultipartReader { chunks }),
                    total,
                ))
            }
        }
    }
}

/// Escapes a value for a quoted multipart header parameter (`"` -> `%22`, no line breaks).
fn header_quote(s: &str) -> String {
    s.replace('"', "%22").replace(['\r', '\n'], " ")
}

/// Expands a leading `~` to the home directory.
pub fn expand_path(path: &str) -> PathBuf {
    let path = path.trim();
    if path == "~" || path.starts_with("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(path[1..].trim_start_matches('/'));
        }
    }
    PathBuf::from(path)
}

/// Content type guessed from the file extension (`application/octet-stream` if unknown).
pub fn mime_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "json" => "application/json",
        "txt" | "log" | "md" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "xml" => "application/xml",
        "yaml" | "yml" => "application/yaml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

#[derive(Clone, Debug)]
pub struct HttpOptions {
    pub timeout: Duration,
    pub follow_redirects: bool,
    /// Accept invalid TLS certs (for local dev servers).
    pub insecure: bool,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(60),
            follow_redirects: true,
            insecure: false,
        }
    }
}

fn has_header(headers: &[(String, String)], name: &str) -> bool {
    headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
}

/// Percent-encodes everything except RFC 3986 unreserved characters (space -> `%20`).
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn has_scheme(url: &str) -> bool {
    match url.find("://") {
        Some(i) => {
            let s = &url[..i];
            !s.is_empty()
                && s.starts_with(|c: char| c.is_ascii_alphabetic())
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        }
        None => false,
    }
}

/// Appends `key=value` pairs (already encoded) to the url, keeping existing query and fragment.
fn append_query(url: &str, pairs: &[String]) -> String {
    if pairs.is_empty() {
        return url.to_string();
    }
    let (base, frag) = match url.find('#') {
        Some(i) => url.split_at(i),
        None => (url, ""),
    };
    let mut out = base.to_string();
    if !out.contains('?') {
        out.push('?');
    } else if !out.ends_with('?') && !out.ends_with('&') {
        out.push('&');
    }
    out.push_str(&pairs.join("&"));
    out.push_str(frag);
    out
}

/// Substitute variables everywhere, merge folder headers (request headers win, case-insensitive),
/// append enabled params to the url, apply auth (request auth unless Inherit, else ctx.auth),
/// set Content-Type for Json/Text/Form bodies when not set explicitly. Adds `http://` when the url
/// has no scheme. Adds a default `User-Agent: slopman/<version>` and `Accept: */*` if absent.
///
/// Errors: `"URL is empty"`.
pub fn prepare(request: &Request, ctx: &ResolvedContext) -> Result<PreparedRequest> {
    let vars = &ctx.variables;
    let sub = |s: &str| substitute(s, vars);

    let mut url = sub(&request.url).trim().to_string();
    if url.is_empty() {
        bail!("URL is empty");
    }
    if !has_scheme(&url) {
        url = format!("http://{url}");
    }

    let mut query: Vec<String> = request
        .params
        .iter()
        .filter(|p| p.enabled && !p.key.is_empty())
        .map(|p| {
            format!(
                "{}={}",
                percent_encode(&sub(&p.key)),
                percent_encode(&sub(&p.value))
            )
        })
        .collect();

    // Headers: folder defaults, overridden (case-insensitively) by request headers.
    let req_headers: Vec<(String, String)> = request
        .headers
        .iter()
        .filter(|h| h.enabled && !h.key.trim().is_empty())
        .map(|h| (sub(h.key.trim()), sub(&h.value)))
        .collect();
    let mut headers: Vec<(String, String)> = ctx
        .headers
        .iter()
        .map(|(k, v)| (sub(k), sub(v)))
        .filter(|(k, _)| !has_header(&req_headers, k))
        .collect();
    headers.extend(req_headers);

    // Auth.
    let auth = match &request.auth {
        Auth::Inherit => &ctx.auth,
        a => a,
    };
    match auth {
        Auth::Inherit | Auth::None => {}
        Auth::Bearer { token } => {
            let token = sub(token);
            let token = token.trim();
            if !token.is_empty() && !has_header(&headers, "authorization") {
                headers.push(("Authorization".into(), format!("Bearer {token}")));
            }
        }
        Auth::Basic { username, password } => {
            let (u, p) = (sub(username), sub(password));
            if !(u.is_empty() && p.is_empty()) && !has_header(&headers, "authorization") {
                let enc = base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}"));
                headers.push(("Authorization".into(), format!("Basic {enc}")));
            }
        }
        Auth::ApiKey {
            key,
            value,
            in_query,
        } => {
            let (k, v) = (sub(key), sub(value));
            let k = k.trim();
            if !k.is_empty() {
                if *in_query {
                    query.push(format!("{}={}", percent_encode(k), percent_encode(&v)));
                } else if !has_header(&headers, k) {
                    headers.push((k.to_string(), v));
                }
            }
        }
    }
    let url = append_query(&url, &query);

    // Body.
    let (body, content_type): (Option<PreparedBody>, Option<String>) = match request.body_kind {
        BodyKind::None => (None, None),
        BodyKind::Json | BodyKind::Text => {
            let b = sub(&request.body);
            let ct = if request.body_kind == BodyKind::Json {
                "application/json"
            } else {
                "text/plain"
            };
            if b.is_empty() {
                (None, None)
            } else {
                (Some(PreparedBody::Bytes(b.into_bytes())), Some(ct.to_string()))
            }
        }
        BodyKind::Form => {
            let rows: Vec<_> = request
                .form
                .iter()
                .filter(|f| f.enabled && !f.key.is_empty())
                .collect();
            if rows.is_empty() {
                (None, None)
            } else {
                let mut ser = url::form_urlencoded::Serializer::new(String::new());
                for f in rows {
                    ser.append_pair(&sub(&f.key), &sub(&f.value));
                }
                (
                    Some(PreparedBody::Bytes(ser.finish().into_bytes())),
                    Some("application/x-www-form-urlencoded".to_string()),
                )
            }
        }
        BodyKind::Multipart => {
            let parts: Vec<MultipartPart> = request
                .form
                .iter()
                .filter(|f| f.enabled && !f.key.is_empty())
                .map(|f| {
                    // Check the `@` file sigil *before* variable substitution so a variable
                    // expanding to `@...` (e.g. `@handle` or `@/etc/passwd`) is never treated as a
                    // local file read. `\@` escapes a literal leading `@`.
                    let value = if let Some(raw_path) = f.value.strip_prefix('@') {
                        let path = sub(raw_path);
                        if !path.trim().is_empty() {
                            PartValue::File(expand_path(&path))
                        } else {
                            PartValue::Text(sub(&f.value))
                        }
                    } else if let Some(escaped) = f.value.strip_prefix("\\@") {
                        PartValue::Text(format!("@{}", sub(escaped)))
                    } else {
                        PartValue::Text(sub(&f.value))
                    };
                    MultipartPart { name: sub(&f.key), value }
                })
                .collect();
            if parts.is_empty() {
                (None, None)
            } else {
                let boundary = format!("slopman-{}", crate::vars::uuid_v4().replace('-', ""));
                let ct = format!("multipart/form-data; boundary={boundary}");
                (Some(PreparedBody::Multipart { boundary, parts }), Some(ct))
            }
        }
        BodyKind::File => {
            let path = sub(&request.body_file);
            if path.trim().is_empty() {
                bail!("No file selected for the body");
            }
            let path = expand_path(&path);
            let ct = mime_for_path(&path).to_string();
            (Some(PreparedBody::File(path)), Some(ct))
        }
    };
    if let Some(ct) = content_type {
        // A user-set Content-Type wins, except for multipart: the boundary must match the body.
        let multipart = matches!(body, Some(PreparedBody::Multipart { .. }));
        if multipart {
            headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
        }
        if multipart || !has_header(&headers, "content-type") {
            headers.push(("Content-Type".into(), ct));
        }
    }
    if !has_header(&headers, "user-agent") {
        headers.push(("User-Agent".into(), USER_AGENT.into()));
    }
    if !has_header(&headers, "accept") {
        headers.push(("Accept".into(), "*/*".into()));
    }

    Ok(PreparedRequest {
        method: request.method,
        url,
        headers,
        body,
    })
}

fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| url.to_string())
}

fn format_duration(d: Duration) -> String {
    if d.subsec_millis() == 0 {
        format!("{}s", d.as_secs())
    } else {
        format!("{:.1}s", d.as_secs_f64())
    }
}

fn io_message(e: &std::io::Error, url: &str, options: &HttpOptions) -> String {
    use std::io::ErrorKind::*;
    // ureq wraps its own errors in io::Error while reading the body.
    if let Some(inner) = e.get_ref().and_then(|i| i.downcast_ref::<ureq::Error>()) {
        return error_message(inner, url, options);
    }
    match e.kind() {
        ConnectionRefused => "Connection refused".into(),
        ConnectionReset => "Connection reset by peer".into(),
        ConnectionAborted => "Connection aborted".into(),
        TimedOut | WouldBlock => format!("Timed out after {}", format_duration(options.timeout)),
        UnexpectedEof => "Connection closed unexpectedly".into(),
        NotFound if e.to_string().contains("resolve") => {
            format!("Could not resolve host {}", host_of(url))
        }
        HostUnreachable => format!("Host {} is unreachable", host_of(url)),
        NetworkUnreachable => "Network is unreachable".into(),
        AddrNotAvailable => "Address not available".into(),
        _ => e.to_string(),
    }
}

fn error_message(e: &ureq::Error, url: &str, options: &HttpOptions) -> String {
    use ureq::Error as E;
    match e {
        E::HostNotFound => format!("Could not resolve host {}", host_of(url)),
        E::Timeout(_) => format!("Timed out after {}", format_duration(options.timeout)),
        E::Io(io) => io_message(io, url, options),
        E::ConnectionFailed => format!("Could not connect to {}", host_of(url)),
        E::TooManyRedirects => "Too many redirects".into(),
        E::RedirectFailed => "Redirect failed".into(),
        E::BadUri(s) => format!("Invalid URL: {s}"),
        E::Http(h) => format!("Invalid request: {h}"),
        E::Tls(s) => format!("TLS error: {s}"),
        E::Rustls(r) => format!("TLS error: {r}"),
        E::Protocol(p) => format!("Protocol error: {p}"),
        E::LargeResponseHeader(..) => "Response headers too large".into(),
        E::Decompress(kind, io) => format!("Could not decompress {kind} response: {io}"),
        other => other.to_string(),
    }
}

/// Sends the request. Non-2xx statuses are NOT errors (they return a Response). Only transport
/// failures (DNS, connect, TLS, timeout) return Err with a short human readable message, e.g.
/// `"Could not resolve host example.invalid"`, `"Connection refused"`, `"Timed out after 60s"`,
/// `"Invalid URL: ..."`, `"TLS error: ..."`.
pub fn execute(prepared: &PreparedRequest, options: &HttpOptions) -> Result<Response> {
    execute_cancellable(prepared, options, &CancelToken::new())
}

/// Like [`execute`], but aborts the underlying socket immediately when `cancel.cancel()` is called.
pub fn execute_cancellable(
    prepared: &PreparedRequest,
    options: &HttpOptions,
    cancel: &CancelToken,
) -> Result<Response> {
    use ureq::http;

    if cancel.is_cancelled() {
        bail!("Request cancelled");
    }

    let parsed = url::Url::parse(&prepared.url).map_err(|e| anyhow!("Invalid URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("Unsupported URL scheme \"{}\"", parsed.scheme());
    }
    let url_string = sanitize_uri(parsed.as_str());
    let url = url_string.as_str();

    let mut config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(options.timeout))
        .max_redirects(if options.follow_redirects { 10 } else { 0 })
        .user_agent(ureq::config::AutoHeaderValue::None)
        .accept(ureq::config::AutoHeaderValue::None)
        .max_idle_connections(0);
    let tls = if options.insecure {
        ureq::tls::TlsConfig::builder()
            .disable_verification(true)
            .build()
    } else {
        ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build()
    };
    config = config.tls_config(tls);
    let agent: ureq::Agent = config.build().into();

    let mut builder = http::Request::builder()
        .method(prepared.method.as_str())
        .uri(url);
    for (k, v) in &prepared.headers {
        let name = http::HeaderName::from_bytes(k.trim().as_bytes())
            .map_err(|_| anyhow!("Invalid header name \"{k}\""))?;
        let value = http::HeaderValue::from_str(v.trim())
            .map_err(|_| anyhow!("Invalid value for header \"{k}\""))?;
        builder = builder.header(name, value);
    }

    let stream = prepared.body.as_ref().map(PreparedBody::open_stream).transpose()?;
    if let Some((_, Some(len))) = &stream
        && !has_header(&prepared.headers, "content-length")
    {
        builder = builder.header(http::header::CONTENT_LENGTH, len.to_string());
    }
    if !cancel.attach(agent.clone()) {
        bail!("Request cancelled");
    }
    let started = Instant::now();
    let result = match stream {
        Some((body, _)) => builder
            .body(body)
            .map_err(|e| anyhow!("Invalid request: {e}"))
            .and_then(|r| {
                agent.run(r).map_err(|e| {
                    if cancel.is_cancelled() {
                        anyhow!("Request cancelled")
                    } else {
                        anyhow!(error_message(&e, url, options))
                    }
                })
            }),
        None => builder
            .body(())
            .map_err(|e| anyhow!("Invalid request: {e}"))
            .and_then(|r| {
                agent.run(r).map_err(|e| {
                    if cancel.is_cancelled() {
                        anyhow!("Request cancelled")
                    } else {
                        anyhow!(error_message(&e, url, options))
                    }
                })
            }),
    };
    let mut response = result?;

    let status = response.status();
    let status_text = status.canonical_reason().unwrap_or("").to_string();
    let final_url = ureq::ResponseExt::get_uri(&response).to_string();
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();

    // Read at most MAX_BODY_BYTES + 1 so we detect truncation immediately without draining
    // arbitrarily large downloads or infinite streams (e.g. SSE).
    let mut reader = response.body_mut().as_reader();
    let mut buf = Vec::new();
    (&mut reader)
        .take((MAX_BODY_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| {
            if cancel.is_cancelled() {
                anyhow!("Request cancelled")
            } else {
                anyhow!(io_message(&e, url, options))
            }
        })?;
    if cancel.is_cancelled() {
        bail!("Request cancelled");
    }
    let truncated = buf.len() > MAX_BODY_BYTES;
    if truncated {
        buf.truncate(MAX_BODY_BYTES);
    }
    let size = response
        .headers()
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&cl| truncated && cl > buf.len() as u64)
        .unwrap_or(buf.len() as u64);
    let elapsed_ms = started.elapsed().as_millis() as u64;

    let body = match String::from_utf8(buf) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    Ok(Response {
        status: status.as_u16(),
        status_text,
        headers,
        body,
        truncated,
        elapsed_ms,
        size_bytes: size,
        url: final_url,
        received_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64),
    })
}

/// Pretty-print JSON with 2-space indent; returns None if `body` is not valid JSON.
/// Keeps key order and number formatting exactly as in the input.
pub fn pretty_json(body: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<serde::de::IgnoredAny>(trimmed).ok()?;

    let mut out = String::with_capacity(trimmed.len() + trimmed.len() / 4);
    let mut indent = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    let mut chars = trimmed.chars().peekable();
    let newline = |out: &mut String, indent: usize| {
        out.push('\n');
        for _ in 0..indent {
            out.push_str("  ");
        }
    };
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '{' | '[' => {
                out.push(c);
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                let close = if c == '{' { '}' } else { ']' };
                if chars.peek() == Some(&close) {
                    chars.next();
                    out.push(close);
                } else {
                    indent += 1;
                    newline(&mut out, indent);
                }
            }
            '}' | ']' => {
                indent = indent.saturating_sub(1);
                newline(&mut out, indent);
                out.push(c);
            }
            ',' => {
                out.push(',');
                newline(&mut out, indent);
            }
            ':' => out.push_str(": "),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    Some(out)
}

/// Quotes a `-F name=@path` file path for curl when it contains `;`, `,` or `"` (which curl
/// would otherwise treat as option / file separators).
fn form_quote(path: &str) -> String {
    if path.contains([';', ',', '"']) {
        format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        path.to_string()
    }
}

/// The file path of a curl `-F name=@path;type=..` value (after the `@`): an optionally
/// double-quoted path, without curl's `;type=` / `;filename=` options.
fn form_file_path(s: &str) -> String {
    let Some(quoted) = s.strip_prefix('"') else {
        return s.split([';', ',']).next().unwrap_or(s).to_string();
    };
    let mut out = String::new();
    let mut chars = quoted.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            // Inside quotes curl only unescapes `\"` and `\\`.
            '\\' => match chars.next() {
                Some(n @ ('"' | '\\')) => out.push(n),
                n => out.extend(std::iter::once('\\').chain(n)),
            },
            c => out.push(c),
        }
    }
    out
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Render a prepared request as a copy-pasteable curl command.
/// The default `User-Agent: slopman/..` and `Accept: */*` headers are omitted.
pub fn to_curl(prepared: &PreparedRequest) -> String {
    let mut parts = vec![format!("curl {}", shell_quote(&prepared.url))];
    let implied = if prepared.body.is_some() {
        Method::Post
    } else {
        Method::Get
    };
    if prepared.method != implied || prepared.method == Method::Head {
        parts.push(format!("-X {}", prepared.method.as_str()));
    }
    let multipart = matches!(prepared.body, Some(PreparedBody::Multipart { .. }));
    for (k, v) in &prepared.headers {
        let default = (k.eq_ignore_ascii_case("user-agent") && v == USER_AGENT)
            || (k.eq_ignore_ascii_case("accept") && v == "*/*")
            // curl writes its own multipart Content-Type (with its own boundary).
            || (multipart && k.eq_ignore_ascii_case("content-type"));
        if !default {
            parts.push(format!("-H {}", shell_quote(&format!("{k}: {v}"))));
        }
    }
    match &prepared.body {
        None => {}
        Some(PreparedBody::Bytes(body)) => parts.push(format!(
            "--data-raw {}",
            shell_quote(&String::from_utf8_lossy(body))
        )),
        Some(PreparedBody::File(path)) => parts.push(format!(
            "--data-binary {}",
            shell_quote(&format!("@{}", path.display()))
        )),
        Some(PreparedBody::Multipart { parts: form, .. }) => {
            for part in form {
                parts.push(match &part.value {
                    PartValue::Text(text) => format!(
                        "--form-string {}",
                        shell_quote(&format!("{}={text}", part.name))
                    ),
                    PartValue::File(path) => format!(
                        "-F {}",
                        shell_quote(&format!("{}=@{}", part.name, form_quote(&path.display().to_string())))
                    ),
                });
            }
        }
    }
    parts.join(" \\\n  ")
}

/// Splits a shell command line into words: handles '..', "..", $'..', backslash escapes and
/// line continuations (`\` + newline, also Windows `^` + newline).
fn shell_words(command: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('\n') => {}
                Some('\r') => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                }
                Some(n) => {
                    cur.push(n);
                    in_word = true;
                }
                None => {}
            },
            '^' if matches!(chars.peek(), Some('\n') | Some('\r')) => {
                while matches!(chars.peek(), Some('\n') | Some('\r')) {
                    chars.next();
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => cur.push(c),
                        None => bail!("Unterminated ' quote"),
                    }
                }
            }
            '$' if chars.peek() == Some(&'\'') => {
                chars.next();
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some('\\') => match chars.next() {
                            Some('n') => cur.push('\n'),
                            Some('t') => cur.push('\t'),
                            Some('r') => cur.push('\r'),
                            Some('0') => cur.push('\0'),
                            Some('x') => {
                                let hex: String = (0..2)
                                    .filter_map(|_| chars.next_if(|c| c.is_ascii_hexdigit()))
                                    .collect();
                                match u8::from_str_radix(&hex, 16) {
                                    Ok(b) => cur.push(b as char),
                                    Err(_) => cur.push_str("\\x"),
                                }
                            }
                            Some('u') => {
                                let hex: String = (0..4)
                                    .filter_map(|_| chars.next_if(|c| c.is_ascii_hexdigit()))
                                    .collect();
                                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                                    Some(ch) => cur.push(ch),
                                    None => cur.push_str("\\u"),
                                }
                            }
                            Some(c) => cur.push(c),
                            None => bail!("Unterminated $' quote"),
                        },
                        Some(c) => cur.push(c),
                        None => bail!("Unterminated $' quote"),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some('\n') => {}
                            Some(c @ ('"' | '\\' | '$' | '`')) => cur.push(c),
                            Some(c) => {
                                cur.push('\\');
                                cur.push(c);
                            }
                            None => bail!("Unterminated \" quote"),
                        },
                        Some(c) => cur.push(c),
                        None => bail!("Unterminated \" quote"),
                    }
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

fn looks_like_json(s: &str) -> bool {
    let t = s.trim_start();
    (t.starts_with('{') || t.starts_with('['))
        && serde_json::from_str::<serde::de::IgnoredAny>(s).is_ok()
}

/// Parse a curl command (as copied from browser devtools) into a Request (id/folder/sort zeroed).
/// Supports -X/--request, -H/--header, -d/--data/--data-raw/--data-binary, -u/--user (basic auth),
/// --url, quoted args with ' and ", and line continuations.
///
/// Also: `--json`, `-A/--user-agent`, `-b/--cookie`, `-e/--referer`, `-I/--head`, `$'..'` quoting.
/// The url's query string is split into `params`. `Authorization: Bearer x` becomes `Auth::Bearer`.
/// The request name is the url path. Errors: `"Not a curl command"`, `"No URL found in curl command"`.
pub fn parse_curl(command: &str) -> Result<Request> {
    let words = shell_words(command.trim())?;
    let mut it = words.into_iter().peekable();
    match it.next() {
        Some(w) if w == "curl" || w.ends_with("/curl") || w.eq_ignore_ascii_case("curl.exe") => {}
        _ => bail!("Not a curl command"),
    }

    let mut method: Option<Method> = None;
    let mut url: Option<String> = None;
    let mut headers: Vec<KeyValue> = Vec::new();
    let mut data: Vec<String> = Vec::new();
    let mut auth = Auth::Inherit;
    let mut json_flag = false;
    // `-F` / `--form-string` rows (multipart), and a file body from `--data-binary @f` / `-T f`.
    let mut multipart: Vec<KeyValue> = Vec::new();
    let mut body_file: Option<String> = None;

    fn header_kv(h: &str) -> Option<KeyValue> {
        let (k, v) = h.split_once(':')?;
        let k = k.trim();
        (!k.is_empty()).then(|| KeyValue::new(k, v.trim()))
    }

    while let Some(w) = it.next() {
        // Split `--opt=value` and short options with attached values (`-XPOST`, `-HName: v`).
        let (opt, inline): (String, Option<String>) = if w.starts_with("--") {
            match w.split_once('=') {
                Some((o, v)) => (o.to_string(), Some(v.to_string())),
                None => (w.clone(), None),
            }
        } else if w.starts_with('-') && w.len() > 2 && !w.starts_with("--") {
            let (o, v) = w.split_at(2);
            if matches!(
                o,
                "-X" | "-H" | "-d" | "-u" | "-A" | "-b" | "-e" | "-o" | "-m" | "-x" | "-F" | "-T"
            ) {
                (o.to_string(), Some(v.to_string()))
            } else {
                (w.clone(), None)
            }
        } else {
            (w.clone(), None)
        };
        let value = |it: &mut std::iter::Peekable<std::vec::IntoIter<String>>| -> Result<String> {
            match inline.clone() {
                Some(v) => Ok(v),
                None => it.next().ok_or_else(|| anyhow!("Missing value for {opt}")),
            }
        };
        match opt.as_str() {
            "-X" | "--request" => {
                let m = value(&mut it)?;
                method = Some(Method::parse(&m).ok_or_else(|| anyhow!("Unsupported method {m}"))?);
            }
            "-H" | "--header" => {
                if let Some(kv) = header_kv(&value(&mut it)?) {
                    headers.push(kv);
                }
            }
            "-d" | "--data" | "--data-binary" | "--data-ascii" => {
                let v = value(&mut it)?;
                if let Some(path) = v.strip_prefix('@')
                    && !path.is_empty()
                    && path != "-"
                {
                    body_file = Some(path.to_string());
                }
                // Kept in `data` too: combined with other data it stays a literal text body.
                data.push(v);
            }
            "--data-raw" | "--data-urlencode" => {
                data.push(value(&mut it)?);
            }
            "-F" | "--form" => {
                let v = value(&mut it)?;
                if let Some((k, val)) = v.split_once('=') {
                    // Drop curl's `;type=..` / `;filename=..` options on file parts.
                    let val = match val.strip_prefix('@') {
                        Some(path) => format!("@{}", form_file_path(path)),
                        None => val.to_string(),
                    };
                    multipart.push(KeyValue::new(k, val));
                }
            }
            "--form-string" => {
                let v = value(&mut it)?;
                if let Some((k, val)) = v.split_once('=') {
                    let val = if val.starts_with('@') || val.starts_with("\\@") {
                        format!("\\{val}")
                    } else {
                        val.to_string()
                    };
                    multipart.push(KeyValue::new(k, val));
                }
            }
            "-T" | "--upload-file" => {
                body_file = Some(value(&mut it)?);
                method = method.or(Some(Method::Put));
            }
            "--json" => {
                data.push(value(&mut it)?);
                json_flag = true;
            }
            "-u" | "--user" => {
                let v = value(&mut it)?;
                let (u, p) = v.split_once(':').unwrap_or((&v, ""));
                auth = Auth::Basic {
                    username: u.to_string(),
                    password: p.to_string(),
                };
            }
            "--url" => url = Some(value(&mut it)?),
            "-A" | "--user-agent" => headers.push(KeyValue::new("User-Agent", value(&mut it)?)),
            "-b" | "--cookie" => headers.push(KeyValue::new("Cookie", value(&mut it)?)),
            "-e" | "--referer" => headers.push(KeyValue::new("Referer", value(&mut it)?)),
            "-I" | "--head" => method = method.or(Some(Method::Head)),
            // Options with a value we don't use.
            "-o" | "--output" | "-m" | "--max-time" | "--connect-timeout" | "-x" | "--proxy"
            | "--resolve" | "--cacert" | "--cert" | "--key" | "-w"
            | "--write-out" | "--retry" | "--max-redirs" | "--proto"
            | "--interface" => {
                value(&mut it)?;
            }
            o if o.starts_with('-') && o.len() > 1 => {} // flags like --compressed, -G, -s, -L, -k, -i
            _ => {
                if url.is_none() {
                    url = Some(w);
                }
            }
        }
    }

    let raw_url = url.ok_or_else(|| anyhow!("No URL found in curl command"))?;
    let (base, params) = split_query(&raw_url);

    let ct_index = headers
        .iter()
        .position(|h| h.key.eq_ignore_ascii_case("content-type"));
    let content_type = ct_index.map(|i| headers[i].value.to_ascii_lowercase());
    let mut body_kind = BodyKind::None;
    let mut body = String::new();
    let mut form = Vec::new();
    let mut file = String::new();
    if !multipart.is_empty() {
        body_kind = BodyKind::Multipart;
        form = multipart;
    } else if let Some(path) = body_file.filter(|_| data.len() <= 1) {
        body_kind = BodyKind::File;
        file = path;
    } else if !data.is_empty() {
        let joined = data.join("&");
        let ct = content_type.as_deref().unwrap_or("");
        if json_flag
            || ct.contains("json")
            || (!ct.contains("x-www-form-urlencoded") && looks_like_json(&joined))
        {
            body_kind = BodyKind::Json;
            body = joined;
            if json_flag && ct_index.is_none() {
                headers.push(KeyValue::new("Content-Type", "application/json"));
            }
        } else if ct.contains("x-www-form-urlencoded")
            || (ct.is_empty() && joined.split('&').all(|p| p.contains('=')))
        {
            body_kind = BodyKind::Form;
            form = url::form_urlencoded::parse(joined.as_bytes())
                .map(|(k, v)| KeyValue::new(k, v))
                .collect();
        } else {
            body_kind = BodyKind::Text;
            body = joined;
        }
    }
    // Drop a Content-Type header that is exactly what the body kind implies anyway.
    if let Some(i) = headers
        .iter()
        .position(|h| h.key.eq_ignore_ascii_case("content-type"))
    {
        let v = headers[i].value.trim().to_ascii_lowercase();
        let implied = match body_kind {
            BodyKind::Json => "application/json",
            BodyKind::Form => "application/x-www-form-urlencoded",
            BodyKind::Text => "text/plain",
            BodyKind::None | BodyKind::File => "",
            // The boundary is generated per request; a pasted one would be stale.
            BodyKind::Multipart => "multipart/form-data",
        };
        if v == implied || (body_kind == BodyKind::Multipart && v.starts_with(implied)) {
            headers.remove(i);
        }
    }
    // Authorization: Bearer -> Auth::Bearer (unless -u was given).
    if auth == Auth::Inherit
        && let Some(i) = headers.iter().position(|h| {
            h.key.eq_ignore_ascii_case("authorization")
                && h.value
                    .get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case("bearer "))
        })
    {
        let token = headers[i].value[7..].trim().to_string();
        headers.remove(i);
        auth = Auth::Bearer { token };
    }

    let method = method.unwrap_or(if body_kind == BodyKind::None {
        Method::Get
    } else {
        Method::Post
    });
    let name = url::Url::parse(&base)
        .ok()
        .map(|u| u.path().to_string())
        .filter(|p| !p.is_empty() && p != "/")
        .unwrap_or_else(|| base.clone());

    Ok(Request {
        id: 0,
        folder_id: None,
        name,
        sort: 0,
        method,
        url: base,
        params,
        headers,
        body_kind,
        body,
        form,
        auth,
        body_file: file,
    })
}

/// Splits `http://x/p?a=1&b=2#f` into (`http://x/p#f`, [a=1, b=2]) with percent-decoding.
pub fn split_query(url: &str) -> (String, Vec<KeyValue>) {
    let (no_frag, frag) = match url.find('#') {
        Some(i) => url.split_at(i),
        None => (url, ""),
    };
    match no_frag.split_once('?') {
        Some((base, q)) => {
            let params = q
                .split('&')
                .filter(|p| !p.is_empty())
                .map(|p| {
                    let (k, v) = p.split_once('=').unwrap_or((p, ""));
                    KeyValue::new(decode_component(k), decode_component(v))
                })
                .collect();
            (format!("{base}{frag}"), params)
        }
        None => (url.to_string(), Vec::new()),
    }
}

/// Percent-decodes (and `+` -> space) a query component.
fn decode_component(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len()
                && bytes[i + 1].is_ascii_hexdigit()
                && bytes[i + 2].is_ascii_hexdigit() =>
            {
                let hex = |b: u8| (b as char).to_digit(16).unwrap_or(0) as u8;
                out.push(hex(bytes[i + 1]) * 16 + hex(bytes[i + 2]));
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encodes characters that `url::Url` leaves raw but `http::Uri` rejects.
/// Encodes `[` and `]` in the path/query/fragment while preserving IPv6 host literals in the
/// authority (e.g. `http://[::1]:8080/?filter[name]=foo`).
fn sanitize_uri(url: &str) -> String {
    let scheme_end = url.find("://").map_or(0, |i| i + 3);
    let auth_end = url[scheme_end..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |i| scheme_end + i);
    let mut out = String::with_capacity(url.len());
    for (idx, c) in url.char_indices() {
        let in_authority = idx < auth_end;
        let encode = matches!(
            c,
            '{' | '}' | '|' | '^' | '`' | '\\' | '"' | '<' | '>' | ' '
        ) || (!in_authority && matches!(c, '[' | ']'));
        if encode {
            out.push_str(&format!("%{:02X}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    fn ctx(vars: &[(&str, &str)]) -> ResolvedContext {
        ResolvedContext {
            variables: vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            auth: Auth::None,
            ..Default::default()
        }
    }

    fn header<'a>(p: &'a PreparedRequest, name: &str) -> Option<&'a str> {
        p.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn prepare_params_and_scheme() {
        let req = Request {
            url: "{{host}}/search?x=1#top".into(),
            params: vec![
                KeyValue::new("q", "a b&c=d/é"),
                KeyValue::new("{{k}}", "{{v}}"),
                KeyValue {
                    key: "off".into(),
                    value: "1".into(),
                    enabled: false,
                },
                KeyValue::new("", "ignored"),
            ],
            ..Default::default()
        };
        let p = prepare(
            &req,
            &ctx(&[
                ("host", "example.com"),
                ("k", "key"),
                ("v", "{{w}}"),
                ("w", "val"),
            ]),
        )
        .unwrap();
        assert_eq!(
            p.url,
            "http://example.com/search?x=1&q=a%20b%26c%3Dd%2F%C3%A9&key=val#top"
        );
        assert_eq!(p.method, Method::Get);
        assert_eq!(p.body, None);
        assert_eq!(header(&p, "user-agent"), Some(USER_AGENT));
        assert_eq!(header(&p, "accept"), Some("*/*"));

        let req = Request {
            url: "https://x.io/".into(),
            params: vec![KeyValue::new("a", "1")],
            ..Default::default()
        };
        assert_eq!(prepare(&req, &ctx(&[])).unwrap().url, "https://x.io/?a=1");
        let req = Request {
            url: "  ".into(),
            ..Default::default()
        };
        assert!(prepare(&req, &ctx(&[])).is_err());
        let req = Request {
            url: "localhost:8080/x?".into(),
            params: vec![KeyValue::new("a", "1")],
            ..Default::default()
        };
        assert_eq!(
            prepare(&req, &ctx(&[])).unwrap().url,
            "http://localhost:8080/x?a=1"
        );
    }

    #[test]
    fn prepare_auth_kinds() {
        let base = Request {
            url: "http://h/".into(),
            ..Default::default()
        };
        let c = ctx(&[("tok", "abc"), ("user", "al:ice")]);

        let r = Request {
            auth: Auth::Bearer {
                token: "{{tok}}".into(),
            },
            ..base.clone()
        };
        assert_eq!(
            header(&prepare(&r, &c).unwrap(), "authorization"),
            Some("Bearer abc")
        );

        let r = Request {
            auth: Auth::Basic {
                username: "{{user}}".into(),
                password: "pw".into(),
            },
            ..base.clone()
        };
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("al:ice:pw")
        );
        assert_eq!(
            header(&prepare(&r, &c).unwrap(), "authorization"),
            Some(expected.as_str())
        );

        let r = Request {
            auth: Auth::ApiKey {
                key: "X-Key".into(),
                value: "{{tok}}".into(),
                in_query: false,
            },
            ..base.clone()
        };
        assert_eq!(header(&prepare(&r, &c).unwrap(), "x-key"), Some("abc"));

        let r = Request {
            auth: Auth::ApiKey {
                key: "api key".into(),
                value: "a/b".into(),
                in_query: true,
            },
            ..base.clone()
        };
        assert_eq!(prepare(&r, &c).unwrap().url, "http://h/?api%20key=a%2Fb");

        // Inherit uses ctx.auth.
        let mut c2 = c.clone();
        c2.auth = Auth::Bearer {
            token: "{{tok}}".into(),
        };
        assert_eq!(
            header(&prepare(&base, &c2).unwrap(), "authorization"),
            Some("Bearer abc")
        );
        // Explicit None on the request disables inherited auth.
        let r = Request {
            auth: Auth::None,
            ..base.clone()
        };
        assert_eq!(header(&prepare(&r, &c2).unwrap(), "authorization"), None);
        // Explicit Authorization header wins.
        let r = Request {
            headers: vec![KeyValue::new("authorization", "Custom x")],
            ..base.clone()
        };
        let p = prepare(&r, &c2).unwrap();
        assert_eq!(
            p.headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .count(),
            1
        );
        assert_eq!(header(&p, "authorization"), Some("Custom x"));
    }

    #[test]
    fn prepare_header_override_and_content_type() {
        let mut c = ctx(&[("v", "1")]);
        c.headers = vec![
            ("X-Folder".into(), "{{v}}".into()),
            ("X-Shared".into(), "folder".into()),
        ];
        let r = Request {
            url: "h".into(),
            method: Method::Post,
            headers: vec![
                KeyValue::new("x-shared", "request"),
                KeyValue::new("User-Agent", "mine"),
                KeyValue {
                    key: "X-Off".into(),
                    value: "1".into(),
                    enabled: false,
                },
            ],
            body_kind: BodyKind::Json,
            body: r#"{"v": "{{v}}"}"#.into(),
            ..Default::default()
        };
        let p = prepare(&r, &c).unwrap();
        assert_eq!(header(&p, "x-folder"), Some("1"));
        assert_eq!(
            p.headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("x-shared"))
                .count(),
            1
        );
        assert_eq!(header(&p, "x-shared"), Some("request"));
        assert_eq!(header(&p, "user-agent"), Some("mine"));
        assert_eq!(header(&p, "x-off"), None);
        assert_eq!(header(&p, "content-type"), Some("application/json"));
        assert_eq!(p.body.as_ref().and_then(PreparedBody::as_bytes), Some(br#"{"v": "1"}"#.as_slice()));

        let r2 = Request {
            body_kind: BodyKind::Text,
            body: "hi".into(),
            ..r.clone()
        };
        assert_eq!(
            header(&prepare(&r2, &c).unwrap(), "content-type"),
            Some("text/plain")
        );

        let r3 = Request {
            body_kind: BodyKind::Form,
            form: vec![
                KeyValue::new("a b", "{{v}}&x"),
                KeyValue {
                    key: "off".into(),
                    value: "".into(),
                    enabled: false,
                },
            ],
            ..r.clone()
        };
        let p3 = prepare(&r3, &c).unwrap();
        assert_eq!(
            header(&p3, "content-type"),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(p3.body.as_ref().and_then(PreparedBody::as_bytes), Some(b"a+b=1%26x".as_slice()));

        let mut r4 = r.clone();
        r4.headers
            .push(KeyValue::new("Content-Type", "application/vnd.api+json"));
        assert_eq!(
            header(&prepare(&r4, &c).unwrap(), "content-type"),
            Some("application/vnd.api+json")
        );

        let r5 = Request {
            body_kind: BodyKind::None,
            ..r.clone()
        };
        let p5 = prepare(&r5, &c).unwrap();
        assert_eq!(p5.body, None);
        assert_eq!(header(&p5, "content-type"), None);
    }

    #[test]
    fn pretty() {
        assert_eq!(pretty_json("nope"), None);
        assert_eq!(pretty_json(""), None);
        assert_eq!(pretty_json("{\"a\":1"), None);
        assert_eq!(pretty_json(" 42 ").as_deref(), Some("42"));
        assert_eq!(
            pretty_json(
                r#"{"z":1,"a":[1,2,{}],"s":"x,{\"y\":[]}","e":[ ],"n":12345678901234567890123}"#
            )
            .as_deref(),
            Some(
                "{\n  \"z\": 1,\n  \"a\": [\n    1,\n    2,\n    {}\n  ],\n  \"s\": \"x,{\\\"y\\\":[]}\",\n  \"e\": [],\n  \"n\": 12345678901234567890123\n}"
            )
        );
    }

    #[test]
    fn curl_parse_devtools() {
        let cmd = r#"curl 'https://api.example.com/v1/items?page=2&q=a%20b' \
  -H 'accept: application/json' \
  -H 'authorization: Bearer tok123' \
  -H "x-quote: it's \"ok\"" \
  --data-raw '{"name":"it'\''s"}' \
  --compressed"#;
        let r = parse_curl(cmd).unwrap();
        assert_eq!(r.method, Method::Post);
        assert_eq!(r.url, "https://api.example.com/v1/items");
        assert_eq!(r.name, "/v1/items");
        assert_eq!(
            r.params,
            vec![KeyValue::new("page", "2"), KeyValue::new("q", "a b")]
        );
        assert_eq!(
            r.headers,
            vec![
                KeyValue::new("accept", "application/json"),
                KeyValue::new("x-quote", "it's \"ok\"")
            ]
        );
        assert_eq!(
            r.auth,
            Auth::Bearer {
                token: "tok123".into()
            }
        );
        assert_eq!(r.body_kind, BodyKind::Json);
        assert_eq!(r.body, r#"{"name":"it's"}"#);

        let r = parse_curl("curl -X PUT -u user:pa:ss -H 'Content-Type: application/x-www-form-urlencoded' -d 'a=1&b=x%20y' --url http://h/p").unwrap();
        assert_eq!(r.method, Method::Put);
        assert_eq!(
            r.auth,
            Auth::Basic {
                username: "user".into(),
                password: "pa:ss".into()
            }
        );
        assert_eq!(r.body_kind, BodyKind::Form);
        assert_eq!(
            r.form,
            vec![KeyValue::new("a", "1"), KeyValue::new("b", "x y")]
        );
        assert!(r.headers.is_empty());

        let r = parse_curl(
            "curl -G https://h/x -XDELETE -d 'plain text body' -H 'Content-Type: text/plain'",
        )
        .unwrap();
        assert_eq!(r.method, Method::Delete);
        assert_eq!(r.body_kind, BodyKind::Text);
        assert_eq!(r.body, "plain text body");

        let r =
            parse_curl("curl $'https://h/x' --data-raw $'{\"a\":\"it\\'s\\\\nnext\"}'").unwrap();
        assert_eq!(r.body, "{\"a\":\"it's\\nnext\"}");
        assert_eq!(r.body_kind, BodyKind::Json);

        let r = parse_curl("curl https://h/").unwrap();
        assert_eq!(
            (r.method, r.body_kind, r.name.as_str()),
            (Method::Get, BodyKind::None, "https://h/")
        );

        assert!(parse_curl("wget http://x").is_err());
        assert!(parse_curl("curl -H 'a: b'").is_err());
        assert!(parse_curl("curl 'unterminated").is_err());
    }

    #[test]
    fn curl_round_trip() {
        let req = Request {
            method: Method::Patch,
            url: "https://h.io/a".into(),
            params: vec![KeyValue::new("q", "x y'z")],
            headers: vec![KeyValue::new("X-Thing", "it's")],
            body_kind: BodyKind::Json,
            body: "{\"a\": \"b'c\"}".into(),
            auth: Auth::Bearer { token: "t".into() },
            ..Default::default()
        };
        let c = ctx(&[]);
        let p = prepare(&req, &c).unwrap();
        let curl = to_curl(&p);
        assert!(curl.starts_with(
            "curl 'https://h.io/a?q=x%20y%27z' \\\n  -X PATCH \\\n  -H 'X-Thing: it'\\''s'"
        ));
        assert!(!curl.contains("User-Agent"));
        let back = parse_curl(&curl).unwrap();
        assert_eq!(back.method, Method::Patch);
        assert_eq!(back.params, req.params);
        assert_eq!(back.body, req.body);
        assert_eq!(back.body_kind, BodyKind::Json);
        assert_eq!(back.auth, req.auth);
        assert_eq!(prepare(&back, &c).unwrap(), p);

        let form = Request {
            method: Method::Post,
            url: "http://h/f".into(),
            body_kind: BodyKind::Form,
            form: vec![KeyValue::new("a", "1 2"), KeyValue::new("b", "&")],
            ..Default::default()
        };
        let p = prepare(&form, &c).unwrap();
        let curl = to_curl(&p);
        assert!(!curl.contains("-X"));
        let back = parse_curl(&curl).unwrap();
        assert_eq!(
            (back.method, back.body_kind.clone(), back.form.clone()),
            (Method::Post, BodyKind::Form, form.form.clone())
        );
        assert_eq!(prepare(&back, &c).unwrap(), p);
    }

    /// Serves one connection: reads the request and answers with `response`. Returns the raw request.
    fn serve_once(response: &'static [u8]) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&data);
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if data.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            stream.write_all(response).unwrap();
            stream.flush().unwrap();
            String::from_utf8_lossy(&data).into_owned()
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn execute_local_server() {
        let (base, handle) = serve_once(
            b"HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\nContent-Length: 14\r\nConnection: close\r\n\r\n{\"error\":\"no\"}",
        );
        let req = Request {
            method: Method::Get,
            url: format!("{base}/thing"),
            params: vec![KeyValue::new("q", "a b")],
            body_kind: BodyKind::Json,
            body: "{\"x\":1}".into(),
            auth: Auth::Bearer {
                token: "tkn".into(),
            },
            ..Default::default()
        };
        let p = prepare(&req, &ctx(&[])).unwrap();
        let resp = execute(&p, &HttpOptions::default());
        let raw = handle.join().unwrap();
        let resp = resp.unwrap();
        let raw_lower = raw.to_ascii_lowercase();
        assert!(raw.starts_with("GET /thing?q=a%20b HTTP/1.1\r\n"), "{raw}");
        assert!(raw_lower.contains("authorization: bearer tkn"));
        assert!(raw_lower.contains(&format!("user-agent: {}", USER_AGENT.to_ascii_lowercase())));
        assert!(raw_lower.contains("content-type: application/json"));
        assert!(raw.ends_with("{\"x\":1}"), "GET body must be sent: {raw}");

        assert_eq!(resp.status, 404);
        assert_eq!(resp.status_text, "Not Found");
        assert_eq!(resp.body, "{\"error\":\"no\"}");
        assert_eq!(resp.size_bytes, 14);
        assert!(!resp.truncated);
        assert!(resp.is_json());
        assert_eq!(
            resp.headers
                .iter()
                .filter(|(k, _)| k == "set-cookie")
                .count(),
            2
        );
        assert_eq!(resp.url, format!("{base}/thing?q=a%20b"));
        assert!(resp.received_at > 0);
    }

    #[test]
    fn execute_connection_refused() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let p = PreparedRequest {
            url: format!("http://127.0.0.1:{port}/"),
            ..Default::default()
        };
        let err = execute(&p, &HttpOptions::default()).unwrap_err();
        assert_eq!(err.to_string(), "Connection refused");
        let p = PreparedRequest {
            url: "ftp://x/".into(),
            ..Default::default()
        };
        assert!(execute(&p, &HttpOptions::default()).is_err());
    }

    #[test]
    fn execute_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_millis(800));
            drop(s);
        });
        let p = PreparedRequest {
            url: format!("http://{addr}/"),
            ..Default::default()
        };
        let opts = HttpOptions {
            timeout: Duration::from_millis(300),
            ..Default::default()
        };
        let err = execute(&p, &opts).unwrap_err();
        assert_eq!(err.to_string(), "Timed out after 0.3s");
        handle.join().unwrap();
    }

    #[test]
    fn execute_cancelled_in_flight() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let _ = accepted_tx.send(());
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
            drop(s);
        });

        let cancel = CancelToken::new();
        let cancel_bg = cancel.clone();
        let p = PreparedRequest {
            url: format!("http://{addr}/slow"),
            ..Default::default()
        };
        let opts = HttpOptions {
            timeout: Duration::from_secs(30),
            ..Default::default()
        };

        let started = Instant::now();
        let client = std::thread::spawn(move || execute_cancellable(&p, &opts, &cancel_bg));
        accepted_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        cancel.cancel();

        let err = client.join().unwrap().unwrap_err();
        assert_eq!(err.to_string(), "Request cancelled");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "cancellation should abort immediately, took {:?}",
            started.elapsed()
        );
        let _ = done_tx.send(());
        server.join().unwrap();
    }

    #[test]
    fn execute_cancelled_before_start() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let p = PreparedRequest {
            url: "http://127.0.0.1:1/".into(),
            ..Default::default()
        };
        let err = execute_cancellable(&p, &HttpOptions::default(), &cancel).unwrap_err();
        assert_eq!(err.to_string(), "Request cancelled");
    }

    fn temp_file(name: &str, contents: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("slopman-test-{}", crate::vars::uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn multipart_body() {
        let file = temp_file("pic.png", b"\x89PNG-bytes");
        let req = Request {
            method: Method::Post,
            url: "https://h/up".into(),
            body_kind: BodyKind::Multipart,
            headers: vec![KeyValue::new("Content-Type", "multipart/form-data; boundary=stale")],
            form: vec![
                KeyValue::new("title", "{{t}}"),
                KeyValue::new("file", format!("@{}", file.display())),
                KeyValue { enabled: false, ..KeyValue::new("off", "x") },
            ],
            ..Default::default()
        };
        let p = prepare(&req, &ctx(&[("t", "Hello")])).unwrap();
        let Some(PreparedBody::Multipart { boundary, parts }) = &p.body else { panic!("{:?}", p.body) };
        assert_eq!(parts.len(), 2);
        let cts: Vec<_> = p.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("content-type")).collect();
        assert_eq!(cts.len(), 1);
        assert_eq!(cts[0].1, format!("multipart/form-data; boundary={boundary}"));

        let bytes = p.body.as_ref().unwrap().load().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nHello\r\n")), "{text}");
        assert!(text.contains("name=\"file\"; filename=\"pic.png\"\r\nContent-Type: image/png\r\n\r\n\u{FFFD}PNG-bytes\r\n"), "{text}");
        assert!(text.ends_with(&format!("--{boundary}--\r\n")));

        let curl = to_curl(&p);
        assert!(curl.contains("--form-string 'title=Hello'"), "{curl}");
        assert!(curl.contains(&format!("-F 'file=@{}'", file.display())), "{curl}");
        assert!(!curl.to_ascii_lowercase().contains("content-type"), "{curl}");
        assert!(!curl.contains("-X"), "{curl}");

        // Missing file: prepare is fine, load reports the path.
        let missing = Request { form: vec![KeyValue::new("f", "@/nonexistent/x.bin")], ..req.clone() };
        let p = prepare(&missing, &ctx(&[])).unwrap();
        let err = p.body.unwrap().load().unwrap_err().to_string();
        assert!(err.starts_with("Could not read file /nonexistent/x.bin"), "{err}");
    }

    #[test]
    fn file_body() {
        let file = temp_file("data.json", b"{\"a\":1}");
        let req = Request {
            method: Method::Put,
            url: "https://h/".into(),
            body_kind: BodyKind::File,
            body_file: "{{dir}}/data.json".into(),
            ..Default::default()
        };
        let dir = file.parent().unwrap().display().to_string();
        let p = prepare(&req, &ctx(&[("dir", &dir)])).unwrap();
        assert_eq!(p.body, Some(PreparedBody::File(file.clone())));
        assert_eq!(header(&p, "content-type"), Some("application/json"));
        assert_eq!(p.body.as_ref().unwrap().load().unwrap(), b"{\"a\":1}");
        let curl = to_curl(&p);
        assert!(curl.contains(&format!("--data-binary '@{}'", file.display())), "{curl}");
        assert!(curl.contains("-X PUT"), "{curl}");

        let empty = Request { body_file: "  ".into(), ..req };
        assert_eq!(prepare(&empty, &ctx(&[])).unwrap_err().to_string(), "No file selected for the body");

        if let Some(home) = dirs::home_dir() {
            assert_eq!(expand_path("~/x/y"), home.join("x/y"));
        }
        assert_eq!(expand_path("/a/b"), PathBuf::from("/a/b"));
    }

    #[test]
    fn curl_parse_files() {
        let r = parse_curl("curl -F 'name=Bob' -F 'avatar=@/tmp/a.png;type=image/png' --form-string 'raw=@literal' https://h/u").unwrap();
        assert_eq!(r.method, Method::Post);
        assert_eq!(r.body_kind, BodyKind::Multipart);
        assert_eq!(
            r.form,
            vec![
                KeyValue::new("name", "Bob"),
                KeyValue::new("avatar", "@/tmp/a.png"),
                KeyValue::new("raw", "\\@literal"),
            ]
        );
        let r = parse_curl("curl -H 'Content-Type: multipart/form-data; boundary=x' -F a=1 https://h/").unwrap();
        assert!(r.headers.is_empty(), "{:?}", r.headers);

        let r = parse_curl("curl --data-binary @body.bin https://h/").unwrap();
        assert_eq!((r.method, r.body_kind.clone(), r.body_file.as_str()), (Method::Post, BodyKind::File, "body.bin"));
        let r = parse_curl("curl -T ./up.txt https://h/").unwrap();
        assert_eq!((r.method, r.body_kind, r.body_file.as_str()), (Method::Put, BodyKind::File, "./up.txt"));
        // --data-raw never reads files.
        let r = parse_curl("curl --data-raw @x https://h/").unwrap();
        assert_eq!((r.body_kind, r.body.as_str()), (BodyKind::Text, "@x"));
        // `@file` mixed with other data can't be a file body: no data is dropped.
        let r = parse_curl("curl -d a=1 -d @extra.txt https://h/").unwrap();
        assert_eq!((r.body_kind, r.body.as_str()), (BodyKind::Text, "a=1&@extra.txt"));
        let r = parse_curl("curl -d@body.json -T/tmp/x https://h/").unwrap();
        assert_eq!((r.body_kind, r.body_file.as_str()), (BodyKind::File, "/tmp/x"));
        let r = parse_curl("curl -T./up.txt https://h/").unwrap();
        assert_eq!((r.method, r.body_file.as_str(), r.url.as_str()), (Method::Put, "./up.txt", "https://h/"));
        // Quoted -F file paths (curl syntax for paths with `;` / `,` / `"`).
        let r = parse_curl(r#"curl -F 'f=@"/tmp/a;b,c\"d.txt";type=text/plain' -F 'g=@/x.bin,/y.bin' https://h/"#).unwrap();
        assert_eq!(r.form, vec![KeyValue::new("f", r#"@/tmp/a;b,c"d.txt"#), KeyValue::new("g", "@/x.bin")]);
    }

    #[test]
    fn curl_multipart_round_trip() {
        let req = Request {
            method: Method::Post,
            url: "https://h/up".into(),
            body_kind: BodyKind::Multipart,
            form: vec![
                KeyValue::new("plain", "@/tmp/plain.txt"),
                KeyValue::new("odd", r#"@/tmp/a;b,c"d\e.txt"#),
                KeyValue::new("text", "it's; a, \"value\""),
            ],
            ..Default::default()
        };
        let curl = to_curl(&prepare(&req, &ctx(&[])).unwrap());
        assert!(curl.contains("-F 'plain=@/tmp/plain.txt'"), "{curl}");
        let back = parse_curl(&curl).unwrap();
        assert_eq!((back.method, back.body_kind, back.form), (Method::Post, BodyKind::Multipart, req.form));
    }

    #[test]
    fn execute_multipart() {
        let file = temp_file("note.txt", b"file contents");
        let (base, handle) = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        let req = Request {
            method: Method::Post,
            url: base,
            body_kind: BodyKind::Multipart,
            form: vec![KeyValue::new("a", "1"), KeyValue::new("doc", format!("@{}", file.display()))],
            ..Default::default()
        };
        let p = prepare(&req, &ctx(&[])).unwrap();
        let resp = execute(&p, &HttpOptions::default()).unwrap();
        let raw = handle.join().unwrap();
        assert_eq!(resp.status, 200);
        assert!(raw.to_ascii_lowercase().contains("content-type: multipart/form-data; boundary=slopman-"), "{raw}");
        assert!(raw.contains("filename=\"note.txt\"\r\nContent-Type: text/plain\r\n\r\nfile contents\r\n"), "{raw}");

        // A missing file fails before connecting.
        let bad = Request { form: vec![KeyValue::new("doc", "@/nonexistent/f")], ..req };
        let p = prepare(&bad, &ctx(&[])).unwrap();
        assert!(execute(&p, &HttpOptions::default()).unwrap_err().to_string().contains("/nonexistent/f"));
    }

    #[test]
    fn multipart_at_prefix_evaluated_before_vars_and_escape() {
        let req = Request {
            method: Method::Post,
            url: "https://h/up".into(),
            body_kind: BodyKind::Multipart,
            form: vec![
                // Variable expanding to `@...` must stay plain text, never read a local file.
                KeyValue::new("handle", "{{user}}"),
                // Explicit `@` before a variable still resolves as a file path.
                KeyValue::new("upload", "@{{file_path}}"),
                // Escaped `\@` sends a literal leading `@`.
                KeyValue::new("literal", "\\@not-a-file"),
            ],
            ..Default::default()
        };
        let p = prepare(
            &req,
            &ctx(&[("user", "@/etc/passwd"), ("file_path", "/tmp/pic.png")]),
        )
        .unwrap();
        let Some(PreparedBody::Multipart { parts, .. }) = p.body else {
            panic!("expected multipart body");
        };
        assert_eq!(
            parts,
            vec![
                MultipartPart {
                    name: "handle".into(),
                    value: PartValue::Text("@/etc/passwd".into()),
                },
                MultipartPart {
                    name: "upload".into(),
                    value: PartValue::File(PathBuf::from("/tmp/pic.png")),
                },
                MultipartPart {
                    name: "literal".into(),
                    value: PartValue::Text("@not-a-file".into()),
                },
            ]
        );

        // `--form-string` with a leading `@` must also prepare as literal text.
        let imported = parse_curl("curl --form-string 'raw=@literal' https://h/up").unwrap();
        let prepared = prepare(&imported, &ctx(&[])).unwrap();
        let Some(PreparedBody::Multipart { parts, .. }) = prepared.body else {
            panic!("expected multipart body");
        };
        assert_eq!(
            parts,
            vec![MultipartPart {
                name: "raw".into(),
                value: PartValue::Text("@literal".into()),
            }]
        );
    }

    #[test]
    fn sanitize_uri_encodes_brackets_outside_authority() {
        assert_eq!(
            sanitize_uri("https://api.example.com/items?filter[name]=foo&sort[0]=asc"),
            "https://api.example.com/items?filter%5Bname%5D=foo&sort%5B0%5D=asc"
        );
        assert_eq!(
            sanitize_uri("http://[::1]:8080/v1/items[0]?filter[id]=1"),
            "http://[::1]:8080/v1/items%5B0%5D?filter%5Bid%5D=1"
        );
    }

    #[test]
    fn execute_bracketed_query_params() {
        let (base, handle) = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        let p = PreparedRequest {
            url: format!("{base}/items?filter[name]=foo"),
            ..Default::default()
        };
        let resp = execute(&p, &HttpOptions::default()).unwrap();
        let raw = handle.join().unwrap();
        assert_eq!(resp.status, 200);
        assert!(raw.starts_with("GET /items?filter%5Bname%5D=foo HTTP/1.1\r\n"), "{raw}");
    }
}
