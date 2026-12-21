//! Import OpenAPI 3.x and Swagger 2.0 specs (JSON or YAML) into folders and requests.
//!
//! Layout of the import: one folder named after the spec title holding `base_url` (from the first
//! server), auth derived from the security schemes, one sub-folder per tag and the requests.
//! Path parameters `{id}` become `{{id}}` variables, defined on the spec folder.
use crate::models::*;
use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Map, Value, json};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportedFolder {
    pub name: String,
    pub requests: Vec<Request>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportedSpec {
    pub title: String,
    pub variables: Vec<KeyValue>,
    pub auth: Auth,
    /// Requests without a tag.
    pub requests: Vec<Request>,
    /// One folder per (first) tag, in order of first appearance.
    pub folders: Vec<ImportedFolder>,
}

impl ImportedSpec {
    pub fn request_count(&self) -> usize {
        self.requests.len() + self.folders.iter().map(|f| f.requests.len()).sum::<usize>()
    }
}

const METHODS: [(&str, Method); 7] = [
    ("get", Method::Get),
    ("post", Method::Post),
    ("put", Method::Put),
    ("patch", Method::Patch),
    ("delete", Method::Delete),
    ("head", Method::Head),
    ("options", Method::Options),
];

/// Parses an OpenAPI 3.x / Swagger 2.0 document given as JSON or YAML text.
pub fn parse(text: &str) -> Result<ImportedSpec> {
    let text = text.trim_start_matches('\u{feff}');
    let doc: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => {
            // Large legitimate specs (e.g. GitHub's, ~11 MB) exceed the default node/event caps,
            // so raise those ceilings while keeping alias-expansion / billion-laughs protections.
            let mut budget = serde_saphyr::Budget::default();
            budget.max_events = 5_000_000;
            budget.max_nodes = 2_000_000;
            budget.max_total_scalar_bytes = 128 * 1024 * 1024;
            budget.max_depth = 128;
            let mut options = serde_saphyr::Options::default();
            options.budget = Some(budget);
            serde_saphyr::from_str_with_options(text, options).map_err(|e| anyhow!("Not valid JSON or YAML: {e}"))?
        }
    };
    if !doc.is_object() {
        bail!("Not an OpenAPI document");
    }
    let swagger2 = doc.get("swagger").and_then(Value::as_str).is_some_and(|v| v.starts_with('2'));
    if !swagger2 && doc.get("openapi").is_none() {
        bail!("Not an OpenAPI document (missing \"openapi\" or \"swagger\" field)");
    }
    let paths = doc.get("paths").and_then(Value::as_object).context("OpenAPI document has no paths")?;

    let title = doc
        .pointer("/info/title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Imported API")
        .to_string();

    let mut spec = ImportedSpec { title, ..Default::default() };
    spec.variables.push(KeyValue::new("base_url", base_url(&doc, swagger2)));
    let (auth, auth_vars) = security(&doc, swagger2);
    spec.auth = auth;
    spec.variables.extend(auth_vars);

    let mut path_vars: Vec<String> = Vec::new();
    for (path, item) in paths {
        let Some(item) = resolve(&doc, item).as_object() else { continue };
        let shared_params = item.get("parameters").and_then(Value::as_array).cloned().unwrap_or_default();
        for (key, method) in METHODS {
            let Some(op) = item.get(key).and_then(Value::as_object) else { continue };
            let request = build_request(&doc, swagger2, path, method, op, &shared_params, &mut path_vars);
            let tag = op.get("tags").and_then(Value::as_array).and_then(|t| t.first()).and_then(Value::as_str);
            match tag {
                Some(tag) => match spec.folders.iter_mut().find(|f| f.name == tag) {
                    Some(folder) => folder.requests.push(request),
                    None => spec.folders.push(ImportedFolder { name: tag.to_string(), requests: vec![request] }),
                },
                None => spec.requests.push(request),
            }
        }
    }
    for name in path_vars {
        if !spec.variables.iter().any(|v| v.key == name) {
            spec.variables.push(KeyValue::new(name, ""));
        }
    }
    if spec.request_count() == 0 {
        bail!("OpenAPI document contains no operations");
    }
    Ok(spec)
}

fn base_url(doc: &Value, swagger2: bool) -> String {
    if swagger2 {
        let host = doc.get("host").and_then(Value::as_str).unwrap_or("localhost");
        let scheme = doc
            .get("schemes")
            .and_then(Value::as_array)
            .and_then(|s| {
                s.iter().filter_map(Value::as_str).find(|s| *s == "https").or_else(|| s.first()?.as_str())
            })
            .unwrap_or("https");
        let base = doc.get("basePath").and_then(Value::as_str).unwrap_or("");
        return format!("{scheme}://{host}{}", base.trim_end_matches('/'));
    }
    let Some(server) = doc.pointer("/servers/0") else { return "http://localhost".into() };
    let mut url = server.get("url").and_then(Value::as_str).unwrap_or("/").to_string();
    // Fill server variables with their defaults.
    if let Some(vars) = server.get("variables").and_then(Value::as_object) {
        for (name, var) in vars {
            let default = var.get("default").map(scalar_string).unwrap_or_default();
            url = url.replace(&format!("{{{name}}}"), &default);
        }
    }
    url.trim_end_matches('/').to_string()
}

/// Auth from the first usable global security requirement (or the first scheme defined).
fn security(doc: &Value, swagger2: bool) -> (Auth, Vec<KeyValue>) {
    let schemes = if swagger2 { doc.get("securityDefinitions") } else { doc.pointer("/components/securitySchemes") };
    let Some(schemes) = schemes.and_then(Value::as_object) else { return (Auth::Inherit, vec![]) };
    let preferred: Vec<String> = doc
        .get("security")
        .and_then(Value::as_array)
        .map(|reqs| reqs.iter().filter_map(Value::as_object).flat_map(|r| r.keys().cloned()).collect())
        .unwrap_or_default();
    let ordered = preferred.iter().filter_map(|n| schemes.get(n)).chain(schemes.values());
    for scheme in ordered {
        let scheme = resolve(doc, scheme);
        let kind = scheme.get("type").and_then(Value::as_str).unwrap_or("");
        let http_scheme = scheme.get("scheme").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
        match kind {
            "http" if http_scheme == "bearer" => {
                return (Auth::Bearer { token: "{{token}}".into() }, vec![KeyValue::new("token", "")]);
            }
            "http" if http_scheme == "basic" => {}
            "basic" => {}
            "oauth2" | "openIdConnect" => {
                return (Auth::Bearer { token: "{{token}}".into() }, vec![KeyValue::new("token", "")]);
            }
            "apiKey" => {
                let name = scheme.get("name").and_then(Value::as_str).unwrap_or("X-API-Key").to_string();
                let location = scheme.get("in").and_then(Value::as_str).unwrap_or("header");
                if location == "cookie" {
                    continue;
                }
                return (
                    Auth::ApiKey { key: name, value: "{{api_key}}".into(), in_query: location == "query" },
                    vec![KeyValue::new("api_key", "")],
                );
            }
            _ => continue,
        }
        // basic
        return (
            Auth::Basic { username: "{{username}}".into(), password: "{{password}}".into() },
            vec![KeyValue::new("username", ""), KeyValue::new("password", "")],
        );
    }
    (Auth::Inherit, vec![])
}

fn build_request(
    doc: &Value,
    swagger2: bool,
    path: &str,
    method: Method,
    op: &Map<String, Value>,
    shared_params: &[Value],
    path_vars: &mut Vec<String>,
) -> Request {
    let name = op
        .get("summary")
        .and_then(Value::as_str)
        .or_else(|| op.get("operationId").and_then(Value::as_str))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{} {path}", method.as_str()));

    // `{id}` -> `{{id}}`
    let mut url = String::from("{{base_url}}");
    let mut rest = path;
    while let Some(start) = rest.find('{') {
        url.push_str(&rest[..start]);
        let Some(len) = rest[start..].find('}') else { break };
        let var = &rest[start + 1..start + len];
        url.push_str(&format!("{{{{{var}}}}}"));
        if !path_vars.iter().any(|v| v == var) {
            path_vars.push(var.to_string());
        }
        rest = &rest[start + len + 1..];
    }
    url.push_str(rest);

    let mut request = Request { name, method, url, auth: Auth::Inherit, ..Default::default() };

    // Operation params override path-item params with the same name+location.
    let mut params: Vec<Value> = Vec::new();
    for p in op.get("parameters").and_then(Value::as_array).into_iter().flatten().chain(shared_params) {
        let p = resolve(doc, p).clone();
        let key = (p.get("name").cloned(), p.get("in").cloned());
        if !params.iter().any(|q| (q.get("name").cloned(), q.get("in").cloned()) == key) {
            params.push(p);
        }
    }

    let mut form_rows: Vec<KeyValue> = Vec::new();
    for p in &params {
        let Some(name) = p.get("name").and_then(Value::as_str) else { continue };
        let required = p.get("required").and_then(Value::as_bool).unwrap_or(false);
        let value = param_example(doc, p);
        let row = KeyValue { key: name.to_string(), value, enabled: required };
        match p.get("in").and_then(Value::as_str) {
            Some("query") => request.params.push(row),
            Some("header") if !is_managed_header(name) => request.headers.push(row),
            Some("formData") => form_rows.push(KeyValue { enabled: true, ..row }),
            Some("body") if swagger2 => {
                if let Some(schema) = p.get("schema") {
                    request.body_kind = BodyKind::Json;
                    request.body = to_pretty(&example_for_schema(doc, schema, 0));
                }
            }
            _ => {}
        }
    }
    if !form_rows.is_empty() {
        request.body_kind = BodyKind::Form;
        request.form = form_rows;
    }

    if let Some(body) = op.get("requestBody").map(|b| resolve(doc, b)) {
        let content = body.get("content").and_then(Value::as_object);
        let pick = |pred: &dyn Fn(&str) -> bool| content.and_then(|c| c.iter().find(|(k, _)| pred(k)));
        if let Some((_, media)) = pick(&|k| k.contains("json")) {
            request.body_kind = BodyKind::Json;
            request.body = to_pretty(&media_example(doc, media));
        } else if let Some((ct, media)) = pick(&|k| k == "application/x-www-form-urlencoded" || k == "multipart/form-data") {
            request.body_kind =
                if ct == "multipart/form-data" { BodyKind::Multipart } else { BodyKind::Form };
            let example = media_example(doc, media);
            request.form = example
                .as_object()
                .map(|o| o.iter().map(|(k, v)| KeyValue::new(k, scalar_string(v))).collect())
                .unwrap_or_default();
        } else if let Some((_, media)) = pick(&|k| k.starts_with("text/") || k.contains("xml")) {
            request.body_kind = BodyKind::Text;
            request.body = match media_example(doc, media) {
                Value::String(s) => s,
                Value::Null => String::new(),
                other => other.to_string(),
            };
        }
    }

    // Operation-level security override: `security: []` means no auth.
    if let Some(sec) = op.get("security").and_then(Value::as_array)
        && sec.is_empty()
    {
        request.auth = Auth::None;
    }
    request
}

fn is_managed_header(name: &str) -> bool {
    ["authorization", "content-type", "accept"].contains(&name.to_ascii_lowercase().as_str())
}

fn param_example(doc: &Value, p: &Value) -> String {
    if let Some(v) = p.get("example") {
        return scalar_string(v);
    }
    if let Some(v) = p.get("examples").and_then(Value::as_object).and_then(|e| e.values().next()) {
        if let Some(v) = resolve(doc, v).get("value") {
            return scalar_string(v);
        }
    }
    let schema = p.get("schema").map(|s| resolve(doc, s)).unwrap_or(p);
    for key in ["example", "default"] {
        if let Some(v) = schema.get(key) {
            return scalar_string(v);
        }
    }
    if let Some(v) = schema.get("enum").and_then(Value::as_array).and_then(|e| e.first()) {
        return scalar_string(v);
    }
    String::new()
}

fn media_example(doc: &Value, media: &Value) -> Value {
    if let Some(v) = media.get("example") {
        return v.clone();
    }
    if let Some(v) = media.get("examples").and_then(Value::as_object).and_then(|e| e.values().next()) {
        if let Some(v) = resolve(doc, v).get("value") {
            return v.clone();
        }
    }
    media.get("schema").map(|s| example_for_schema(doc, s, 0)).unwrap_or(Value::Null)
}

/// Builds a sample value from a JSON schema (examples/defaults first, then type placeholders).
fn example_for_schema(doc: &Value, schema: &Value, depth: usize) -> Value {
    if depth > 8 {
        return Value::Null;
    }
    let schema = resolve(doc, schema);
    for key in ["example", "default"] {
        if let Some(v) = schema.get(key) {
            return v.clone();
        }
    }
    if let Some(v) = schema.get("examples").and_then(Value::as_array).and_then(|e| e.first()) {
        return v.clone();
    }
    if let Some(v) = schema.get("enum").and_then(Value::as_array).and_then(|e| e.first()) {
        return v.clone();
    }
    for key in ["allOf"] {
        if let Some(parts) = schema.get(key).and_then(Value::as_array) {
            let mut merged = Map::new();
            for part in parts {
                if let Value::Object(o) = example_for_schema(doc, part, depth + 1) {
                    merged.extend(o);
                }
            }
            return Value::Object(merged);
        }
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(first) = schema.get(key).and_then(Value::as_array).and_then(|v| v.first()) {
            return example_for_schema(doc, first, depth + 1);
        }
    }
    let ty = match schema.get("type") {
        Some(Value::String(s)) => s.as_str(),
        Some(Value::Array(types)) => types.iter().filter_map(Value::as_str).find(|t| *t != "null").unwrap_or("null"),
        _ if schema.get("properties").is_some() => "object",
        _ if schema.get("items").is_some() => "array",
        _ => "",
    };
    match ty {
        "object" => {
            let mut out = Map::new();
            if let Some(props) = schema.get("properties").and_then(Value::as_object) {
                for (name, prop) in props {
                    if resolve(doc, prop).get("readOnly").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    out.insert(name.clone(), example_for_schema(doc, prop, depth + 1));
                }
            }
            Value::Object(out)
        }
        "array" => match schema.get("items") {
            Some(items) => json!([example_for_schema(doc, items, depth + 1)]),
            None => json!([]),
        },
        "string" => match schema.get("format").and_then(Value::as_str) {
            Some("date-time") => json!("2024-01-01T00:00:00Z"),
            Some("date") => json!("2024-01-01"),
            Some("email") => json!("user@example.com"),
            Some("uuid") => json!("00000000-0000-0000-0000-000000000000"),
            Some("uri") | Some("url") => json!("https://example.com"),
            _ => json!(""),
        },
        "integer" => json!(0),
        "number" => json!(0.0),
        "boolean" => json!(false),
        _ => Value::Null,
    }
}

/// Follows local `$ref`s (`#/components/...`, `#/definitions/...`), up to 16 hops.
fn resolve<'a>(doc: &'a Value, mut value: &'a Value) -> &'a Value {
    for _ in 0..16 {
        let Some(reference) = value.get("$ref").and_then(Value::as_str) else { return value };
        let Some(pointer) = reference.strip_prefix('#') else { return value };
        match doc.pointer(pointer) {
            Some(target) => value = target,
            None => return value,
        }
    }
    value
}

fn scalar_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn to_pretty(v: &Value) -> String {
    if v.is_null() { String::new() } else { serde_json::to_string_pretty(v).unwrap_or_default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const YAML: &str = r#"
openapi: 3.0.3
info:
  title: Pet Store
servers:
  - url: https://{env}.example.com/v1/
    variables:
      env:
        default: api
security:
  - bearerAuth: []
components:
  securitySchemes:
    bearerAuth:
      type: http
      scheme: bearer
  schemas:
    Pet:
      type: object
      properties:
        id: { type: integer, readOnly: true }
        name: { type: string, example: Rex }
        tags: { type: array, items: { type: string } }
  parameters:
    Limit:
      name: limit
      in: query
      schema: { type: integer, default: 20 }
paths:
  /pets:
    get:
      tags: [pets]
      summary: List pets
      parameters:
        - $ref: '#/components/parameters/Limit'
        - name: X-Trace
          in: header
          required: true
          example: abc
    post:
      tags: [pets]
      operationId: createPet
      requestBody:
        content:
          application/json:
            schema: { $ref: '#/components/schemas/Pet' }
  /pets/{petId}:
    parameters:
      - name: petId
        in: path
        required: true
        schema: { type: string }
    delete:
      tags: [pets]
      summary: Delete pet
  /health:
    get:
      security: []
"#;

    #[test]
    fn parses_openapi3_yaml() {
        let spec = parse(YAML).unwrap();
        assert_eq!(spec.title, "Pet Store");
        assert_eq!(spec.variables[0], KeyValue::new("base_url", "https://api.example.com/v1"));
        assert!(spec.variables.contains(&KeyValue::new("token", "")));
        assert!(spec.variables.contains(&KeyValue::new("petId", "")));
        assert_eq!(spec.auth, Auth::Bearer { token: "{{token}}".into() });
        assert_eq!(spec.folders.len(), 1);
        let pets = &spec.folders[0];
        assert_eq!(pets.name, "pets");
        assert_eq!(pets.requests.len(), 3);

        let list = &pets.requests[0];
        assert_eq!(list.name, "List pets");
        assert_eq!(list.url, "{{base_url}}/pets");
        assert_eq!(list.params, vec![KeyValue { key: "limit".into(), value: "20".into(), enabled: false }]);
        assert_eq!(list.headers, vec![KeyValue::new("X-Trace", "abc")]);

        let create = &pets.requests[1];
        assert_eq!(create.name, "createPet");
        assert_eq!(create.method, Method::Post);
        assert_eq!(create.body_kind, BodyKind::Json);
        let body: Value = serde_json::from_str(&create.body).unwrap();
        assert_eq!(body, json!({"name": "Rex", "tags": [""]}));

        assert_eq!(pets.requests[2].url, "{{base_url}}/pets/{{petId}}");
        assert_eq!(spec.requests.len(), 1);
        assert_eq!(spec.requests[0].name, "GET /health");
        assert_eq!(spec.requests[0].auth, Auth::None);
    }

    #[test]
    fn parses_swagger2_json() {
        let doc = json!({
            "swagger": "2.0",
            "info": {"title": "Old API"},
            "host": "old.example.com",
            "basePath": "/api",
            "schemes": ["http", "https"],
            "securityDefinitions": {"key": {"type": "apiKey", "name": "X-Key", "in": "header"}},
            "definitions": {"User": {"type": "object", "properties": {"email": {"type": "string", "format": "email"}}}},
            "paths": {
                "/users": {"post": {"parameters": [{"name": "body", "in": "body", "schema": {"$ref": "#/definitions/User"}}]}},
                "/login": {"post": {"parameters": [{"name": "user", "in": "formData", "type": "string"}]}}
            }
        });
        let spec = parse(&doc.to_string()).unwrap();
        assert_eq!(spec.variables[0].value, "https://old.example.com/api");
        assert_eq!(spec.auth, Auth::ApiKey { key: "X-Key".into(), value: "{{api_key}}".into(), in_query: false });
        let users = spec.requests.iter().find(|r| r.url.ends_with("/users")).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&users.body).unwrap(), json!({"email": "user@example.com"}));
        let login = spec.requests.iter().find(|r| r.url.ends_with("/login")).unwrap();
        assert_eq!(login.body_kind, BodyKind::Form);
        assert_eq!(login.form[0].key, "user");
    }

    #[test]
    fn rejects_non_openapi() {
        assert!(parse("hello: world").is_err());
        assert!(parse("not yaml: [").is_err());
    }

    #[test]
    fn rejects_yaml_billion_laughs() {
        let yaml = "\
a: &a [\"lol\", \"lol\", \"lol\", \"lol\", \"lol\", \"lol\", \"lol\", \"lol\", \"lol\"]
b: &b [*a, *a, *a, *a, *a, *a, *a, *a, *a]
c: &c [*b, *b, *b, *b, *b, *b, *b, *b, *b]
d: &d [*c, *c, *c, *c, *c, *c, *c, *c, *c]
e: &e [*d, *d, *d, *d, *d, *d, *d, *d, *d]
f: &f [*e, *e, *e, *e, *e, *e, *e, *e, *e]
";
        assert!(parse(yaml).is_err());
    }
}

#[cfg(test)]
mod file_tests {
    /// `SPEC=path cargo test -p slopman-core --release spec_file -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn spec_file() {
        let path = std::env::var("SPEC").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let t = std::time::Instant::now();
        let spec = super::parse(&text).unwrap();
        println!(
            "{path}: '{}' {} requests in {} folders, vars {:?}, auth {:?} ({:?})",
            spec.title,
            spec.request_count(),
            spec.folders.len(),
            spec.variables.iter().map(|v| (&v.key, &v.value)).take(5).collect::<Vec<_>>(),
            spec.auth,
            t.elapsed()
        );
        let db = crate::Db::open_in_memory().unwrap();
        let t = std::time::Instant::now();
        db.import_openapi(None, &spec).unwrap();
        println!("db import {:?}, {} requests", t.elapsed(), db.list_requests().unwrap().len());
    }
}
