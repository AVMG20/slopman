//! SQLite storage. All methods take `&self`; `Db` is used from the UI thread only.
use crate::models::*;
use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::path::{Path, PathBuf};

pub struct Db {
    conn: Connection,
}

/// Default database location: `~/Library/Application Support/slopman/slopman.db` (via `dirs::data_dir`).
pub fn default_path() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("slopman")
        .join("slopman.db")
}

/// Schema migrations, applied in order. `PRAGMA user_version` = number of applied migrations.
const MIGRATIONS: &[&str] = &[
    // v1
    r#"
    CREATE TABLE folders (
        id INTEGER PRIMARY KEY,
        parent_id INTEGER REFERENCES folders(id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        sort INTEGER NOT NULL DEFAULT 0,
        auth TEXT NOT NULL DEFAULT '"Inherit"',
        variables TEXT NOT NULL DEFAULT '[]',
        headers TEXT NOT NULL DEFAULT '[]',
        expanded INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX folders_parent ON folders(parent_id, sort);
    CREATE TABLE requests (
        id INTEGER PRIMARY KEY,
        folder_id INTEGER REFERENCES folders(id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        sort INTEGER NOT NULL DEFAULT 0,
        method TEXT NOT NULL DEFAULT 'GET',
        url TEXT NOT NULL DEFAULT '',
        params TEXT NOT NULL DEFAULT '[]',
        headers TEXT NOT NULL DEFAULT '[]',
        body_kind TEXT NOT NULL DEFAULT 'None',
        body TEXT NOT NULL DEFAULT '',
        form TEXT NOT NULL DEFAULT '[]',
        auth TEXT NOT NULL DEFAULT '"Inherit"'
    );
    CREATE INDEX requests_folder ON requests(folder_id, sort);
    CREATE TABLE responses (
        request_id INTEGER PRIMARY KEY REFERENCES requests(id) ON DELETE CASCADE,
        status INTEGER NOT NULL,
        status_text TEXT NOT NULL,
        headers TEXT NOT NULL,
        body TEXT NOT NULL,
        truncated INTEGER NOT NULL,
        elapsed_ms INTEGER NOT NULL,
        size_bytes INTEGER NOT NULL,
        url TEXT NOT NULL,
        received_at INTEGER NOT NULL
    );
    CREATE TABLE settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    "#,
    // v2
    "ALTER TABLE requests ADD COLUMN body_file TEXT NOT NULL DEFAULT '';",
];

const FOLDER_COLS: &str = "id, parent_id, name, sort, auth, variables, headers, expanded";
const REQUEST_COLS: &str =
    "id, folder_id, name, sort, method, url, params, headers, body_kind, body, form, auth, body_file";

fn to_json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

/// Lenient JSON column decoding: corrupt values fall back to defaults instead of failing the load.
fn from_json<T: serde::de::DeserializeOwned + Default>(s: &str) -> T {
    serde_json::from_str(s).unwrap_or_default()
}

fn body_kind_str(k: &BodyKind) -> &'static str {
    match k {
        BodyKind::None => "None",
        BodyKind::Json => "Json",
        BodyKind::Text => "Text",
        BodyKind::Form => "Form",
        BodyKind::Multipart => "Multipart",
        BodyKind::File => "File",
    }
}

fn parse_body_kind(s: &str) -> BodyKind {
    match s {
        "Json" => BodyKind::Json,
        "Text" => BodyKind::Text,
        "Form" => BodyKind::Form,
        "Multipart" => BodyKind::Multipart,
        "File" => BodyKind::File,
        _ => BodyKind::None,
    }
}

fn folder_from_row(r: &Row) -> rusqlite::Result<Folder> {
    Ok(Folder {
        id: r.get(0)?,
        parent_id: r.get(1)?,
        name: r.get(2)?,
        sort: r.get(3)?,
        auth: from_json(&r.get::<_, String>(4)?),
        variables: from_json(&r.get::<_, String>(5)?),
        headers: from_json(&r.get::<_, String>(6)?),
        expanded: r.get(7)?,
    })
}

fn request_from_row(r: &Row) -> rusqlite::Result<Request> {
    Ok(Request {
        id: r.get(0)?,
        folder_id: r.get(1)?,
        name: r.get(2)?,
        sort: r.get(3)?,
        method: Method::parse(&r.get::<_, String>(4)?).unwrap_or_default(),
        url: r.get(5)?,
        params: from_json(&r.get::<_, String>(6)?),
        headers: from_json(&r.get::<_, String>(7)?),
        body_kind: parse_body_kind(&r.get::<_, String>(8)?),
        body: r.get(9)?,
        form: from_json(&r.get::<_, String>(10)?),
        auth: from_json(&r.get::<_, String>(11)?),
        body_file: r.get(12)?,
    })
}

fn merge_kv(target: &mut Vec<(String, String)>, rows: &[KeyValue], case_insensitive: bool) {
    for kv in rows
        .iter()
        .filter(|kv| kv.enabled && !kv.key.trim().is_empty())
    {
        let key = kv.key.trim();
        let pos = target.iter().position(|(k, _)| {
            if case_insensitive {
                k.eq_ignore_ascii_case(key)
            } else {
                k == key
            }
        });
        match pos {
            Some(i) => target[i] = (key.to_string(), kv.value.clone()),
            None => target.push((key.to_string(), kv.value.clone())),
        }
    }
}

impl Db {
    /// Opens (creating dirs/file if needed) and migrates. Enables WAL + foreign keys.
    /// A brand new database is seeded with an "Example" folder.
    pub fn open(path: &Path) -> Result<Db> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("Could not create directory {}", dir.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("Could not open database {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let db = Db { conn };
        let fresh = db.init()?;
        if fresh {
            db.seed_example()?;
        }
        Ok(db)
    }

    /// Empty in-memory database (not seeded). Mostly for tests.
    pub fn open_in_memory() -> Result<Db> {
        let db = Db {
            conn: Connection::open_in_memory()?,
        };
        db.init()?;
        Ok(db)
    }

    /// Enables foreign keys and runs migrations. Returns true if the database was brand new.
    fn init(&self) -> Result<bool> {
        self.conn.pragma_update(None, "foreign_keys", "ON")?;
        self.conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: usize =
            self.conn
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize;
        if version > MIGRATIONS.len() {
            bail!("Database was created by a newer version of slopman (schema v{version})");
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(sql)
                .with_context(|| format!("Migration {} failed", i + 1))?;
            tx.pragma_update(None, "user_version", (i + 1) as i64)?;
            tx.commit()?;
        }
        Ok(version == 0)
    }

    /// Creates the "Example" folder with a few httpbin requests.
    pub fn seed_example(&self) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let mut folder = self.create_folder(None, "Example")?;
        folder.expanded = true;
        folder.variables = vec![
            KeyValue::new("base_url", "https://httpbin.org"),
            KeyValue::new("token", "secret123"),
        ];
        folder.auth = Auth::Bearer {
            token: "{{token}}".into(),
        };
        self.update_folder(&folder)?;

        let mut get = self.create_request(Some(folder.id), "Get")?;
        get.url = "{{base_url}}/get".into();
        get.params = vec![KeyValue::new("hello", "world")];
        self.update_request(&get)?;

        let mut post = self.create_request(Some(folder.id), "Post JSON")?;
        post.method = Method::Post;
        post.url = "{{base_url}}/post".into();
        post.body_kind = BodyKind::Json;
        post.body = "{\n  \"name\": \"slopman\",\n  \"id\": \"{{$uuid}}\",\n  \"tags\": [\"fast\", \"small\"]\n}".into();
        self.update_request(&post)?;

        let mut bearer = self.create_request(Some(folder.id), "Bearer auth")?;
        bearer.url = "{{base_url}}/bearer".into();
        bearer.auth = Auth::Inherit;
        self.update_request(&bearer)?;
        tx.commit()?;
        Ok(())
    }

    // ---- tree ----
    pub fn list_folders(&self) -> Result<Vec<Folder>> {
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT {FOLDER_COLS} FROM folders ORDER BY sort, id"
        ))?;
        let rows = st.query_map([], folder_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_requests(&self) -> Result<Vec<RequestSummary>> {
        let mut st = self.conn.prepare_cached(
            "SELECT id, folder_id, name, method, sort FROM requests ORDER BY sort, id",
        )?;
        let rows = st.query_map([], |r| {
            Ok(RequestSummary {
                id: r.get(0)?,
                folder_id: r.get(1)?,
                name: r.get(2)?,
                method: Method::parse(&r.get::<_, String>(3)?).unwrap_or_default(),
                sort: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- folders ----
    pub fn get_folder(&self, id: Id) -> Result<Folder> {
        self.conn
            .prepare_cached(&format!("SELECT {FOLDER_COLS} FROM folders WHERE id = ?1"))?
            .query_row([id], folder_from_row)
            .optional()?
            .ok_or_else(|| anyhow!("Folder {id} not found"))
    }

    /// Appends at the end of the parent. Returns the new folder.
    pub fn create_folder(&self, parent_id: Option<Id>, name: &str) -> Result<Folder> {
        let sort: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort), -1) + 1 FROM folders WHERE parent_id IS ?1",
            [parent_id],
            |r| r.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO folders (parent_id, name, sort) VALUES (?1, ?2, ?3)",
            params![parent_id, name, sort],
        )?;
        self.get_folder(self.conn.last_insert_rowid())
    }

    /// Saves every field of the folder (name, auth, variables, headers, expanded, parent, sort).
    /// Fails if the new parent would create a cycle.
    pub fn update_folder(&self, folder: &Folder) -> Result<()> {
        if let Some(p) = folder.parent_id {
            self.check_no_cycle(folder.id, p)?;
        }
        let n = self.conn.execute(
            "UPDATE folders SET parent_id = ?2, name = ?3, sort = ?4, auth = ?5, variables = ?6,
             headers = ?7, expanded = ?8 WHERE id = ?1",
            params![
                folder.id,
                folder.parent_id,
                folder.name,
                folder.sort,
                to_json(&folder.auth),
                to_json(&folder.variables),
                to_json(&folder.headers),
                folder.expanded,
            ],
        )?;
        if n == 0 {
            bail!("Folder {} not found", folder.id);
        }
        Ok(())
    }

    pub fn set_folder_expanded(&self, id: Id, expanded: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE folders SET expanded = ?2 WHERE id = ?1",
            params![id, expanded],
        )?;
        Ok(())
    }

    /// Deletes the folder with all sub-folders and requests (and their responses).
    pub fn delete_folder(&self, id: Id) -> Result<()> {
        self.conn
            .execute("DELETE FROM folders WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Recursively copies a folder (name + " copy") and its sub-folders/requests right after the
    /// original. Returns the copied root folder.
    pub fn duplicate_folder(&self, id: Id) -> Result<Folder> {
        let tx = self.conn.unchecked_transaction()?;
        let orig = self.get_folder(id)?;
        let mut ids = self.folder_ids_in(orig.parent_id)?;
        let copy_id = self.copy_folder_tree(id, orig.parent_id, Some(&format!("{} copy", orig.name)))?;
        let pos = ids
            .iter()
            .position(|&i| i == id)
            .map_or(ids.len(), |p| p + 1);
        ids.insert(pos, copy_id);
        self.renumber_folders(&ids)?;
        tx.commit()?;
        self.get_folder(copy_id)
    }

    fn copy_folder_tree(
        &self,
        src_id: Id,
        dst_parent: Option<Id>,
        override_name: Option<&str>,
    ) -> Result<Id> {
        let src = self.get_folder(src_id)?;
        let name = override_name.unwrap_or(&src.name);
        let mut dst = self.create_folder(dst_parent, name)?;
        dst = Folder {
            id: dst.id,
            parent_id: dst.parent_id,
            name: dst.name,
            sort: dst.sort,
            ..src
        };
        self.update_folder(&dst)?;

        for req_id in self.request_ids_in(Some(src_id))? {
            let orig_req = self.get_request(req_id)?;
            let mut new_req = self.create_request(Some(dst.id), &orig_req.name)?;
            new_req = Request {
                id: new_req.id,
                folder_id: new_req.folder_id,
                sort: new_req.sort,
                ..orig_req
            };
            self.update_request(&new_req)?;
        }

        for child_id in self.folder_ids_in(Some(src_id))? {
            self.copy_folder_tree(child_id, Some(dst.id), None)?;
        }
        Ok(dst.id)
    }

    // ---- requests ----
    pub fn get_request(&self, id: Id) -> Result<Request> {
        self.conn
            .prepare_cached(&format!(
                "SELECT {REQUEST_COLS} FROM requests WHERE id = ?1"
            ))?
            .query_row([id], request_from_row)
            .optional()?
            .ok_or_else(|| anyhow!("Request {id} not found"))
    }

    /// Creates a `GET` request with empty url, appended at the end of the folder.
    pub fn create_request(&self, folder_id: Option<Id>, name: &str) -> Result<Request> {
        let sort: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort), -1) + 1 FROM requests WHERE folder_id IS ?1",
            [folder_id],
            |r| r.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO requests (folder_id, name, sort) VALUES (?1, ?2, ?3)",
            params![folder_id, name, sort],
        )?;
        self.get_request(self.conn.last_insert_rowid())
    }

    /// Inserts a fully specified request (e.g. from `http::parse_curl`) at the end of `folder_id`
    /// (ignores `request.id`, `request.folder_id` and `request.sort`). Returns the stored request.
    pub fn insert_request(&self, folder_id: Option<Id>, request: &Request) -> Result<Request> {
        let tx = self.conn.unchecked_transaction()?;
        let new = self.insert_request_inner(folder_id, request)?;
        tx.commit()?;
        Ok(new)
    }

    fn insert_request_inner(&self, folder_id: Option<Id>, request: &Request) -> Result<Request> {
        let mut new = self.create_request(folder_id, &request.name)?;
        new = Request {
            id: new.id,
            folder_id: new.folder_id,
            sort: new.sort,
            ..request.clone()
        };
        self.update_request(&new)?;
        Ok(new)
    }

    /// Saves every field of the request.
    pub fn update_request(&self, request: &Request) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE requests SET folder_id = ?2, name = ?3, sort = ?4, method = ?5, url = ?6, params = ?7,
             headers = ?8, body_kind = ?9, body = ?10, form = ?11, auth = ?12,
             body_file = ?13 WHERE id = ?1",
            params![
                request.id,
                request.folder_id,
                request.name,
                request.sort,
                request.method.as_str(),
                request.url,
                to_json(&request.params),
                to_json(&request.headers),
                body_kind_str(&request.body_kind),
                request.body,
                to_json(&request.form),
                to_json(&request.auth),
                request.body_file,
            ],
        )?;
        if n == 0 {
            bail!("Request {} not found", request.id);
        }
        Ok(())
    }

    pub fn rename_request(&self, id: Id, name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE requests SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(())
    }

    pub fn rename_folder(&self, id: Id, name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE folders SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(())
    }

    /// Copies the request (name + " copy") right after the original. Returns the copy.
    pub fn duplicate_request(&self, id: Id) -> Result<Request> {
        let tx = self.conn.unchecked_transaction()?;
        let orig = self.get_request(id)?;
        let mut ids = self.request_ids_in(orig.folder_id)?;
        let mut copy = self.create_request(orig.folder_id, &format!("{} copy", orig.name))?;
        copy = Request {
            id: copy.id,
            name: copy.name,
            ..orig.clone()
        };
        self.update_request(&copy)?;
        let pos = ids
            .iter()
            .position(|&i| i == id)
            .map_or(ids.len(), |p| p + 1);
        ids.insert(pos, copy.id);
        self.renumber_requests(&ids)?;
        tx.commit()?;
        self.get_request(copy.id)
    }

    pub fn delete_request(&self, id: Id) -> Result<()> {
        self.conn
            .execute("DELETE FROM requests WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Moves a request into `folder_id` at position `index` (0-based among requests of that folder),
    /// renumbering sort values.
    pub fn move_request(&self, id: Id, folder_id: Option<Id>, index: usize) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        self.get_request(id)?;
        if let Some(f) = folder_id {
            self.get_folder(f)?;
        }
        let mut ids: Vec<Id> = self
            .request_ids_in(folder_id)?
            .into_iter()
            .filter(|&i| i != id)
            .collect();
        ids.insert(index.min(ids.len()), id);
        self.conn.execute(
            "UPDATE requests SET folder_id = ?2 WHERE id = ?1",
            params![id, folder_id],
        )?;
        self.renumber_requests(&ids)?;
        tx.commit()?;
        Ok(())
    }

    /// Moves a folder under `parent_id` at `index` (among sibling folders). Must refuse moving a
    /// folder into itself or a descendant.
    pub fn move_folder(&self, id: Id, parent_id: Option<Id>, index: usize) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        self.get_folder(id)?;
        if let Some(p) = parent_id {
            self.get_folder(p)?;
            self.check_no_cycle(id, p)?;
        }
        let mut ids: Vec<Id> = self
            .folder_ids_in(parent_id)?
            .into_iter()
            .filter(|&i| i != id)
            .collect();
        ids.insert(index.min(ids.len()), id);
        self.conn.execute(
            "UPDATE folders SET parent_id = ?2 WHERE id = ?1",
            params![id, parent_id],
        )?;
        self.renumber_folders(&ids)?;
        tx.commit()?;
        Ok(())
    }

    /// Errors if `new_parent` is `id` or one of its descendants.
    fn check_no_cycle(&self, id: Id, new_parent: Id) -> Result<()> {
        let mut cur = Some(new_parent);
        let mut steps = 0;
        while let Some(c) = cur {
            if c == id {
                bail!("Cannot move a folder into itself or one of its subfolders");
            }
            steps += 1;
            if steps > 10_000 {
                bail!("Folder hierarchy is corrupt (cycle detected)");
            }
            cur = self
                .conn
                .prepare_cached("SELECT parent_id FROM folders WHERE id = ?1")?
                .query_row([c], |r| r.get::<_, Option<Id>>(0))
                .optional()?
                .flatten();
        }
        Ok(())
    }

    fn request_ids_in(&self, folder_id: Option<Id>) -> Result<Vec<Id>> {
        let mut st = self
            .conn
            .prepare_cached("SELECT id FROM requests WHERE folder_id IS ?1 ORDER BY sort, id")?;
        let rows = st.query_map([folder_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn folder_ids_in(&self, parent_id: Option<Id>) -> Result<Vec<Id>> {
        let mut st = self
            .conn
            .prepare_cached("SELECT id FROM folders WHERE parent_id IS ?1 ORDER BY sort, id")?;
        let rows = st.query_map([parent_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn renumber_requests(&self, ids: &[Id]) -> Result<()> {
        let mut st = self
            .conn
            .prepare_cached("UPDATE requests SET sort = ?2 WHERE id = ?1")?;
        for (i, id) in ids.iter().enumerate() {
            st.execute(params![id, i as i64])?;
        }
        Ok(())
    }

    fn renumber_folders(&self, ids: &[Id]) -> Result<()> {
        let mut st = self
            .conn
            .prepare_cached("UPDATE folders SET sort = ?2 WHERE id = ?1")?;
        for (i, id) in ids.iter().enumerate() {
            st.execute(params![id, i as i64])?;
        }
        Ok(())
    }

    /// Folder chain from the root down to `folder_id` (inclusive).
    fn folder_chain(&self, folder_id: Option<Id>) -> Result<Vec<Folder>> {
        let mut chain = Vec::new();
        let mut cur = folder_id;
        while let Some(id) = cur {
            if chain.iter().any(|f: &Folder| f.id == id) || chain.len() > 10_000 {
                break;
            }
            let f = self.get_folder(id)?;
            cur = f.parent_id;
            chain.push(f);
        }
        chain.reverse();
        Ok(chain)
    }

    fn resolve_chain(chain: &[Folder], own_auth: Option<&Auth>) -> ResolvedContext {
        let mut ctx = ResolvedContext::default();
        for f in chain {
            merge_kv(&mut ctx.variables, &f.variables, false);
            merge_kv(&mut ctx.headers, &f.headers, true);
        }
        match own_auth {
            Some(a) if *a != Auth::Inherit => ctx.auth = a.clone(),
            _ => match chain.iter().rev().find(|f| f.auth != Auth::Inherit) {
                Some(f) => {
                    ctx.auth = f.auth.clone();
                    ctx.auth_source = Some(f.id);
                }
                None => ctx.auth = Auth::None,
            },
        }
        ctx
    }

    // ---- resolution ----
    /// Walks the folder chain of the request and merges variables, headers and auth.
    /// If the request's own auth is not `Inherit`, that wins (auth_source = None).
    pub fn resolve_context(&self, request: &Request) -> Result<ResolvedContext> {
        let chain = self.folder_chain(request.folder_id)?;
        Ok(Self::resolve_chain(&chain, Some(&request.auth)))
    }

    /// Same as above but for a folder (used to show "inherited from" hints in the folder view).
    /// Includes the folder itself: if its own auth is not `Inherit`, auth_source = `folder_id`.
    pub fn resolve_folder_context(&self, folder_id: Id) -> Result<ResolvedContext> {
        let chain = self.folder_chain(Some(folder_id))?;
        Ok(Self::resolve_chain(&chain, None))
    }

    /// What a folder inherits from its ancestors only (excludes the folder's own settings).
    /// For a root folder this is empty with `Auth::None`.
    pub fn inherited_folder_context(&self, folder_id: Id) -> Result<ResolvedContext> {
        let parent = self.get_folder(folder_id)?.parent_id;
        let chain = self.folder_chain(parent)?;
        Ok(Self::resolve_chain(&chain, None))
    }

    // ---- responses (only the latest response per request is kept) ----
    pub fn save_response(&self, request_id: Id, response: &Response) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO responses (request_id, status, status_text, headers, body, truncated,
             elapsed_ms, size_bytes, url, received_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                request_id,
                response.status,
                response.status_text,
                to_json(&response.headers),
                response.body,
                response.truncated,
                response.elapsed_ms as i64,
                response.size_bytes as i64,
                response.url,
                response.received_at,
            ],
        )?;
        Ok(())
    }

    pub fn last_response(&self, request_id: Id) -> Result<Option<Response>> {
        let r = self
            .conn
            .prepare_cached(
                "SELECT status, status_text, headers, body, truncated, elapsed_ms, size_bytes, url, received_at
                 FROM responses WHERE request_id = ?1",
            )?
            .query_row([request_id], |r| {
                Ok(Response {
                    status: r.get(0)?,
                    status_text: r.get(1)?,
                    headers: from_json(&r.get::<_, String>(2)?),
                    body: r.get(3)?,
                    truncated: r.get(4)?,
                    elapsed_ms: r.get::<_, i64>(5)? as u64,
                    size_bytes: r.get::<_, i64>(6)? as u64,
                    url: r.get(7)?,
                    received_at: r.get(8)?,
                })
            })
            .optional()?;
        Ok(r)
    }

    // ---- small key/value settings store for UI state (open tabs, sidebar width, ...) ----
    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
            .query_row([key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

impl Db {
    /// Creates a folder for an imported OpenAPI spec (with variables + auth), a sub-folder per tag,
    /// and all requests. Returns the new top folder.
    pub fn import_openapi(&self, parent_id: Option<Id>, spec: &crate::openapi::ImportedSpec) -> Result<Folder> {
        let tx = self.conn.unchecked_transaction()?;
        let mut root = self.create_folder(parent_id, &spec.title)?;
        root.variables = spec.variables.clone();
        root.auth = spec.auth.clone();
        root.expanded = true;
        self.update_folder(&root)?;
        for request in &spec.requests {
            self.insert_request_inner(Some(root.id), request)?;
        }
        for group in &spec.folders {
            let folder = self.create_folder(Some(root.id), &group.name)?;
            for request in &group.requests {
                self.insert_request_inner(Some(folder.id), request)?;
            }
        }
        tx.commit()?;
        Ok(root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(db: &Db, table: &str) -> i64 {
        db.conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn upgrade_from_v1() {
        let dir = std::env::temp_dir().join(format!("slopman-test-{}", crate::vars::uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("v1.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATIONS[0]).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            conn.execute("INSERT INTO requests (name, body_kind) VALUES ('old', 'Form')", []).unwrap();
        }
        let db = Db::open(&path).unwrap();
        let r = &db.list_requests().unwrap()[0];
        let r = db.get_request(r.id).unwrap();
        assert_eq!((r.name.as_str(), r.body_kind, r.body_file.as_str()), ("old", BodyKind::Form, ""));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn migrations_and_seed() {
        let dir = std::env::temp_dir().join(format!("slopman-test-{}", crate::vars::uuid_v4()));
        let path = dir.join("nested").join("test.db");
        {
            let db = Db::open(&path).unwrap();
            let version: i64 = db
                .conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(version, MIGRATIONS.len() as i64);
            let mode: String = db
                .conn
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode.to_lowercase(), "wal");
            let folders = db.list_folders().unwrap();
            assert_eq!(folders.len(), 1);
            assert_eq!(folders[0].name, "Example");
            assert!(folders[0].expanded);
            assert_eq!(
                folders[0].auth,
                Auth::Bearer {
                    token: "{{token}}".into()
                }
            );
            let reqs = db.list_requests().unwrap();
            let names: Vec<_> = reqs.iter().map(|r| r.name.as_str()).collect();
            assert_eq!(names, ["Get", "Post JSON", "Bearer auth"]);
            assert_eq!(reqs[1].method, Method::Post);
            let bearer = db.get_request(reqs[2].id).unwrap();
            let ctx = db.resolve_context(&bearer).unwrap();
            assert_eq!(ctx.auth_source, Some(folders[0].id));
            let p = crate::http::prepare(&bearer, &ctx).unwrap();
            assert_eq!(p.url, "https://httpbin.org/bearer");
            assert!(
                p.headers
                    .contains(&("Authorization".into(), "Bearer secret123".into()))
            );
            db.rename_folder(folders[0].id, "Renamed").unwrap();
        }
        // Re-open: no second seed, data persisted.
        let db = Db::open(&path).unwrap();
        let folders = db.list_folders().unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].name, "Renamed");
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn crud() {
        let db = Db::open_in_memory().unwrap();
        assert!(db.list_folders().unwrap().is_empty());
        let a = db.create_folder(None, "A").unwrap();
        let b = db.create_folder(None, "B").unwrap();
        assert_eq!((a.sort, b.sort), (0, 1));
        let mut a2 = a.clone();
        a2.variables = vec![KeyValue::new("x", "1")];
        a2.headers = vec![KeyValue {
            key: "X-H".into(),
            value: "v".into(),
            enabled: false,
        }];
        a2.auth = Auth::ApiKey {
            key: "k".into(),
            value: "v".into(),
            in_query: true,
        };
        db.update_folder(&a2).unwrap();
        assert_eq!(db.get_folder(a.id).unwrap(), a2);
        db.set_folder_expanded(a.id, true).unwrap();
        assert!(db.get_folder(a.id).unwrap().expanded);

        let r = db.create_request(Some(a.id), "R").unwrap();
        assert_eq!(r.method, Method::Get);
        assert_eq!(r.url, "");
        assert_eq!(r.auth, Auth::Inherit);
        let full = Request {
            method: Method::Patch,
            url: "http://x/{{y}}".into(),
            params: vec![KeyValue::new("p", "1")],
            headers: vec![KeyValue::new("H", "2")],
            body_kind: BodyKind::Multipart,
            body: "raw".into(),
            form: vec![KeyValue::new("f", "3")],
            body_file: "~/upload.bin".into(),
            auth: Auth::Basic {
                username: "u".into(),
                password: "p".into(),
            },
            ..r.clone()
        };
        db.update_request(&full).unwrap();
        assert_eq!(db.get_request(r.id).unwrap(), full);
        db.rename_request(r.id, "Renamed").unwrap();
        assert_eq!(db.get_request(r.id).unwrap().name, "Renamed");

        let r2 = db.create_request(Some(a.id), "R2").unwrap();
        assert_eq!(r2.sort, 1);
        let copy = db.duplicate_request(r.id).unwrap();
        assert_eq!(copy.name, "Renamed copy");
        assert_eq!(copy.url, full.url);
        assert_eq!(copy.body_file, full.body_file);
        let order: Vec<_> = db
            .list_requests()
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(order, [r.id, copy.id, r2.id]);

        let resp = Response {
            status: 201,
            status_text: "Created".into(),
            headers: vec![("a".into(), "1".into()), ("a".into(), "2".into())],
            body: "{}".into(),
            truncated: false,
            elapsed_ms: 12,
            size_bytes: 2,
            url: "http://x".into(),
            received_at: 1000,
        };
        assert_eq!(db.last_response(r.id).unwrap(), None);
        db.save_response(r.id, &resp).unwrap();
        let resp2 = Response {
            status: 500,
            ..resp.clone()
        };
        db.save_response(r.id, &resp2).unwrap();
        assert_eq!(db.last_response(r.id).unwrap(), Some(resp2));
        assert_eq!(count(&db, "responses"), 1);
        db.delete_request(r.id).unwrap();
        assert_eq!(count(&db, "responses"), 0);
        assert!(db.get_request(r.id).is_err());

        assert_eq!(db.get_setting("k").unwrap(), None);
        db.set_setting("k", "v1").unwrap();
        db.set_setting("k", "v2").unwrap();
        assert_eq!(db.get_setting("k").unwrap().as_deref(), Some("v2"));

        let root = db.create_request(None, "root").unwrap();
        assert_eq!(root.folder_id, None);
        assert_eq!(root.sort, 0);
    }

    #[test]
    fn cascade_delete() {
        let db = Db::open_in_memory().unwrap();
        let a = db.create_folder(None, "A").unwrap();
        let b = db.create_folder(Some(a.id), "B").unwrap();
        let c = db.create_folder(Some(b.id), "C").unwrap();
        let other = db.create_folder(None, "Other").unwrap();
        let r1 = db.create_request(Some(a.id), "r1").unwrap();
        let r3 = db.create_request(Some(c.id), "r3").unwrap();
        let keep = db.create_request(Some(other.id), "keep").unwrap();
        db.save_response(r3.id, &Response::default()).unwrap();
        db.save_response(keep.id, &Response::default()).unwrap();
        db.delete_folder(a.id).unwrap();
        let folders: Vec<_> = db
            .list_folders()
            .unwrap()
            .into_iter()
            .map(|f| f.id)
            .collect();
        assert_eq!(folders, [other.id]);
        let reqs: Vec<_> = db
            .list_requests()
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(reqs, [keep.id]);
        assert!(db.get_request(r1.id).is_err());
        assert_eq!(count(&db, "responses"), 1);
    }

    #[test]
    fn moves() {
        let db = Db::open_in_memory().unwrap();
        let a = db.create_folder(None, "A").unwrap();
        let b = db.create_folder(Some(a.id), "B").unwrap();
        let c = db.create_folder(Some(b.id), "C").unwrap();
        let d = db.create_folder(None, "D").unwrap();

        assert!(db.move_folder(a.id, Some(a.id), 0).is_err());
        assert!(db.move_folder(a.id, Some(c.id), 0).is_err());
        assert!(db.move_folder(b.id, Some(c.id), 0).is_err());
        let mut bad = db.get_folder(a.id).unwrap();
        bad.parent_id = Some(b.id);
        assert!(db.update_folder(&bad).is_err());
        assert_eq!(db.get_folder(a.id).unwrap().parent_id, None);

        // Move C to root at the front.
        db.move_folder(c.id, None, 0).unwrap();
        let roots: Vec<_> = db
            .list_folders()
            .unwrap()
            .into_iter()
            .filter(|f| f.parent_id.is_none())
            .map(|f| f.id)
            .collect();
        assert_eq!(roots, [c.id, a.id, d.id]);
        // Move A under D (index beyond end clamps).
        db.move_folder(a.id, Some(d.id), 99).unwrap();
        assert_eq!(db.get_folder(a.id).unwrap().parent_id, Some(d.id));

        let r1 = db.create_request(Some(d.id), "r1").unwrap();
        let r2 = db.create_request(Some(d.id), "r2").unwrap();
        let r3 = db.create_request(Some(d.id), "r3").unwrap();
        db.move_request(r3.id, Some(d.id), 0).unwrap();
        let in_d = |db: &Db, f: Option<Id>| -> Vec<Id> {
            db.list_requests()
                .unwrap()
                .into_iter()
                .filter(|r| r.folder_id == f)
                .map(|r| r.id)
                .collect()
        };
        assert_eq!(in_d(&db, Some(d.id)), [r3.id, r1.id, r2.id]);
        db.move_request(r3.id, Some(d.id), 2).unwrap();
        assert_eq!(in_d(&db, Some(d.id)), [r1.id, r2.id, r3.id]);
        db.move_request(r1.id, None, 0).unwrap();
        assert_eq!(in_d(&db, None), [r1.id]);
        assert_eq!(in_d(&db, Some(d.id)), [r2.id, r3.id]);
        assert!(db.move_request(r1.id, Some(9999), 0).is_err());
    }

    #[test]
    fn resolve_inheritance() {
        let db = Db::open_in_memory().unwrap();
        let mut root = db.create_folder(None, "root").unwrap();
        root.variables = vec![
            KeyValue::new("host", "root.example"),
            KeyValue::new("only_root", "r"),
            KeyValue {
                key: "disabled".into(),
                value: "x".into(),
                enabled: false,
            },
            KeyValue::new("", "empty-key"),
        ];
        root.headers = vec![
            KeyValue::new("X-Common", "root"),
            KeyValue::new("X-Root", "1"),
        ];
        root.auth = Auth::Basic {
            username: "u".into(),
            password: "p".into(),
        };
        db.update_folder(&root).unwrap();

        let mut mid = db.create_folder(Some(root.id), "mid").unwrap();
        mid.variables = vec![
            KeyValue::new("host", "mid.example"),
            KeyValue::new("mid", "m"),
        ];
        mid.headers = vec![KeyValue::new("x-common", "mid")];
        db.update_folder(&mid).unwrap();

        let mut leaf = db.create_folder(Some(mid.id), "leaf").unwrap();
        leaf.variables = vec![KeyValue::new("mid", "leaf-wins")];
        db.update_folder(&leaf).unwrap();

        let mut req = db.create_request(Some(leaf.id), "r").unwrap();
        let ctx = db.resolve_context(&req).unwrap();
        let get = |k: &str| {
            ctx.variables
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("host"), Some("mid.example"));
        assert_eq!(get("only_root"), Some("r"));
        assert_eq!(get("mid"), Some("leaf-wins"));
        assert_eq!(get("disabled"), None);
        assert_eq!(get(""), None);
        assert_eq!(ctx.variables.len(), 3);
        assert_eq!(
            ctx.headers,
            vec![
                ("x-common".to_string(), "mid".to_string()),
                ("X-Root".to_string(), "1".to_string())
            ]
        );
        assert_eq!(ctx.auth, root.auth);
        assert_eq!(ctx.auth_source, Some(root.id));

        // Nearer folder auth wins; explicit None counts as set.
        mid.auth = Auth::None;
        db.update_folder(&mid).unwrap();
        let ctx = db.resolve_context(&req).unwrap();
        assert_eq!(
            (ctx.auth.clone(), ctx.auth_source),
            (Auth::None, Some(mid.id))
        );

        // Request auth wins.
        req.auth = Auth::Bearer { token: "t".into() };
        let ctx = db.resolve_context(&req).unwrap();
        assert_eq!(
            (ctx.auth, ctx.auth_source),
            (Auth::Bearer { token: "t".into() }, None)
        );

        // No auth anywhere.
        let lone = db.create_request(None, "lone").unwrap();
        let ctx = db.resolve_context(&lone).unwrap();
        assert_eq!((ctx.auth, ctx.auth_source), (Auth::None, None));
        assert!(ctx.variables.is_empty());

        let fctx = db.resolve_folder_context(leaf.id).unwrap();
        assert_eq!(fctx.auth_source, Some(mid.id));
        let ictx = db.inherited_folder_context(mid.id).unwrap();
        assert_eq!(ictx.auth_source, Some(root.id));
        assert_eq!(
            ictx.variables.iter().find(|(k, _)| k == "host").unwrap().1,
            "root.example"
        );
    }

    #[test]
    fn duplicate_folder_recursive() {
        let db = Db::open_in_memory().unwrap();
        let mut a = db.create_folder(None, "A").unwrap();
        a.variables = vec![KeyValue::new("env", "prod")];
        a.auth = Auth::Bearer { token: "tok".into() };
        db.update_folder(&a).unwrap();

        let _b = db.create_folder(None, "B").unwrap();
        let child = db.create_folder(Some(a.id), "Sub").unwrap();
        let mut r1 = db.create_request(Some(a.id), "RootReq").unwrap();
        r1.url = "https://example.com".into();
        db.update_request(&r1).unwrap();
        let _r2 = db.create_request(Some(child.id), "SubReq").unwrap();

        let copy = db.duplicate_folder(a.id).unwrap();
        assert_eq!(copy.name, "A copy");
        assert_eq!(copy.variables, a.variables);
        assert_eq!(copy.auth, a.auth);

        // Inserted right after A, before B.
        let top: Vec<String> = db
            .list_folders()
            .unwrap()
            .into_iter()
            .filter(|f| f.parent_id.is_none())
            .map(|f| f.name)
            .collect();
        assert_eq!(top, vec!["A", "A copy", "B"]);

        // Subfolder and requests copied with distinct ids.
        let sub_copies: Vec<_> = db
            .list_folders()
            .unwrap()
            .into_iter()
            .filter(|f| f.parent_id == Some(copy.id))
            .collect();
        assert_eq!(sub_copies.len(), 1);
        assert_eq!(sub_copies[0].name, "Sub");

        let reqs = db.list_requests().unwrap();
        let copied_root_reqs: Vec<_> = reqs.iter().filter(|r| r.folder_id == Some(copy.id)).collect();
        assert_eq!(copied_root_reqs.len(), 1);
        assert_eq!(copied_root_reqs[0].name, "RootReq");
        assert_ne!(copied_root_reqs[0].id, r1.id);

        let copied_sub_reqs: Vec<_> = reqs
            .iter()
            .filter(|r| r.folder_id == Some(sub_copies[0].id))
            .collect();
        assert_eq!(copied_sub_reqs.len(), 1);
        assert_eq!(copied_sub_reqs[0].name, "SubReq");
    }

    #[test]
    fn import_openapi_transactional() {
        let db = Db::open_in_memory().unwrap();
        let spec = crate::openapi::ImportedSpec {
            title: "Petstore".into(),
            variables: vec![KeyValue::new("base_url", "https://api.example.com")],
            auth: Auth::Inherit,
            requests: vec![Request {
                name: "Health".into(),
                method: Method::Get,
                url: "{{base_url}}/health".into(),
                ..Default::default()
            }],
            folders: vec![crate::openapi::ImportedFolder {
                name: "Pets".into(),
                requests: vec![Request {
                    name: "List Pets".into(),
                    method: Method::Get,
                    url: "{{base_url}}/pets".into(),
                    ..Default::default()
                }],
            }],
        };
        let root = db.import_openapi(None, &spec).unwrap();
        assert_eq!(root.name, "Petstore");
        assert_eq!(count(&db, "folders"), 2);
        assert_eq!(count(&db, "requests"), 2);
    }
}
