use serde::{Deserialize, Serialize};

pub type Id = i64;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyValue {
    pub key: String,
    pub value: String,
    pub enabled: bool,
}

impl KeyValue {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self { key: key.into(), value: value.into(), enabled: true }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Method {
    #[default]
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
    Options,
}

impl Method {
    pub const ALL: [Method; 7] = [
        Method::Get, Method::Post, Method::Put, Method::Patch, Method::Delete, Method::Head, Method::Options,
    ];
    pub fn as_str(&self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
            Method::Head => "HEAD",
            Method::Options => "OPTIONS",
        }
    }
    pub fn parse(s: &str) -> Option<Method> {
        Method::ALL.into_iter().find(|m| m.as_str().eq_ignore_ascii_case(s))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BodyKind {
    #[default]
    None,
    Json,
    Text,
    /// application/x-www-form-urlencoded, uses `Request::form`
    Form,
    /// multipart/form-data, uses `Request::form`; a value starting with `@` is a file path
    /// (like curl's `-F name=@path`).
    Multipart,
    /// Raw body read from the file at `Request::body_file`.
    File,
}

/// Auth config. Requests and folders default to `Inherit` (walk up to the parent folder);
/// a root folder with `Inherit` behaves like `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Auth {
    #[default]
    Inherit,
    None,
    Bearer { token: String },
    Basic { username: String, password: String },
    /// `in_query == false` -> sent as header `key: value`, else as query param.
    ApiKey { key: String, value: String, in_query: bool },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: Id,
    pub parent_id: Option<Id>,
    pub name: String,
    pub sort: i64,
    pub auth: Auth,
    /// Variables usable as `{{name}}` in all descendant requests. Child folders override parents.
    pub variables: Vec<KeyValue>,
    /// Default headers applied to all descendant requests (request headers override by name).
    pub headers: Vec<KeyValue>,
    /// UI state: expanded in the sidebar tree.
    pub expanded: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: Id,
    pub folder_id: Option<Id>,
    pub name: String,
    pub sort: i64,
    pub method: Method,
    pub url: String,
    pub params: Vec<KeyValue>,
    pub headers: Vec<KeyValue>,
    pub body_kind: BodyKind,
    pub body: String,
    pub form: Vec<KeyValue>,
    pub auth: Auth,
    /// Path of the file sent as the body when `body_kind == BodyKind::File` (may use `{{vars}}`).
    #[serde(default)]
    pub body_file: String,
}

/// Lightweight row for the sidebar tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestSummary {
    pub id: Id,
    pub folder_id: Option<Id>,
    pub name: String,
    pub method: Method,
    pub sort: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    /// Body decoded as UTF-8 (lossy). Large bodies are truncated to `http::MAX_BODY_BYTES`.
    pub body: String,
    pub truncated: bool,
    pub elapsed_ms: u64,
    /// Size of the received body in bytes (before truncation).
    pub size_bytes: u64,
    /// Final URL that was requested (after variable substitution and query params).
    pub url: String,
    /// Unix timestamp (seconds) when the response was received.
    pub received_at: i64,
}

impl Response {
    pub fn content_type(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str())
    }
    pub fn is_json(&self) -> bool {
        self.content_type().is_some_and(|c| c.contains("json"))
            || matches!(self.body.trim_start().chars().next(), Some('{') | Some('['))
    }
}

/// Everything inherited from the folder chain of a request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedContext {
    /// Merged variables, root folder first, nearest folder wins.
    pub variables: Vec<(String, String)>,
    /// Merged folder default headers (nearest folder wins by case-insensitive name).
    pub headers: Vec<(String, String)>,
    /// Effective auth after resolving `Inherit` (never `Inherit`).
    pub auth: Auth,
    /// Folder that supplied the auth (None if none / request-level).
    pub auth_source: Option<Id>,
}
