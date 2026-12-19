//! Shared app state: the SQLite database handle as a GPUI global, plus the in-memory tree snapshot
//! used by the shell (sidebar, tabs, quick open). OWNER: shell agent.
use gpui::{App, Global};
use slopman_core::{Db, Folder, Id, Method, RequestSummary};
use std::collections::HashMap;
use std::rc::Rc;

pub struct AppDb(pub Rc<Db>);
impl Global for AppDb {}

pub fn init(cx: &mut App) {
    let path = slopman_core::db::default_path();
    let db = Db::open(&path).unwrap_or_else(|e| panic!("failed to open database {}: {e:#}", path.display()));
    cx.set_global(AppDb(Rc::new(db)));
}

/// The database. Cheap to clone; only use on the main thread.
pub fn db(cx: &App) -> Rc<Db> {
    cx.global::<AppDb>().0.clone()
}

/// Reads a UI setting, ignoring errors.
pub fn setting(cx: &App, key: &str) -> Option<String> {
    db(cx).get_setting(key).ok().flatten()
}

/// Writes a UI setting, logging errors.
pub fn set_setting(cx: &App, key: &str, value: &str) {
    if let Err(err) = db(cx).set_setting(key, value) {
        eprintln!("slopman: could not save setting {key}: {err:#}");
    }
}

const KEY_INSECURE_TLS: &str = "insecure_tls";

pub fn insecure_tls(cx: &App) -> bool {
    setting(cx, KEY_INSECURE_TLS).is_some_and(|v| v == "1")
}

pub fn set_insecure_tls(cx: &App, insecure: bool) {
    set_setting(cx, KEY_INSECURE_TLS, if insecure { "1" } else { "0" });
}

const KEY_TIMEOUT: &str = "request_timeout_secs";
/// Timeout choices offered in the request menu (seconds).
pub const TIMEOUT_CHOICES: [u64; 4] = [10, 30, 60, 300];
const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// Total time allowed for a request (connect + send + receive).
pub fn request_timeout(cx: &App) -> std::time::Duration {
    let secs = setting(cx, KEY_TIMEOUT)
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|s| *s > 0)
        .unwrap_or(DEFAULT_TIMEOUT_SECS);
    std::time::Duration::from_secs(secs)
}

pub fn set_request_timeout(cx: &App, secs: u64) {
    set_setting(cx, KEY_TIMEOUT, &secs.to_string());
}

/// Something that can be opened in a tab / shown in the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Item {
    Request(Id),
    Folder(Id),
}

impl Item {
    /// Compact text form used to persist open tabs ("r12" / "f3").
    pub fn encode(self) -> String {
        match self {
            Item::Request(id) => format!("r{id}"),
            Item::Folder(id) => format!("f{id}"),
        }
    }

    pub fn decode(s: &str) -> Option<Item> {
        let (kind, id) = s.split_at_checked(1)?;
        let id: Id = id.parse().ok()?;
        match kind {
            "r" => Some(Item::Request(id)),
            "f" => Some(Item::Folder(id)),
            _ => None,
        }
    }
}

/// Snapshot of all folders and request summaries (tiny; reloaded from the DB after every change).
#[derive(Default)]
pub struct Tree {
    pub folders: Vec<Folder>,
    pub requests: Vec<RequestSummary>,
    folder_ix: HashMap<Id, usize>,
    request_ix: HashMap<Id, usize>,
}

impl Tree {
    pub fn load(db: &Db) -> Tree {
        let mut folders = db.list_folders().unwrap_or_else(|err| {
            eprintln!("slopman: could not load folders: {err:#}");
            Vec::new()
        });
        let mut requests = db.list_requests().unwrap_or_else(|err| {
            eprintln!("slopman: could not load requests: {err:#}");
            Vec::new()
        });
        folders.sort_by_key(|f| (f.sort, f.id));
        requests.sort_by_key(|r| (r.sort, r.id));
        let folder_ix = folders.iter().enumerate().map(|(i, f)| (f.id, i)).collect();
        let request_ix = requests.iter().enumerate().map(|(i, r)| (r.id, i)).collect();
        Tree { folders, requests, folder_ix, request_ix }
    }

    pub fn folder(&self, id: Id) -> Option<&Folder> {
        self.folder_ix.get(&id).map(|&i| &self.folders[i])
    }

    pub fn request(&self, id: Id) -> Option<&RequestSummary> {
        self.request_ix.get(&id).map(|&i| &self.requests[i])
    }

    pub fn contains(&self, item: Item) -> bool {
        match item {
            Item::Request(id) => self.request_ix.contains_key(&id),
            Item::Folder(id) => self.folder_ix.contains_key(&id),
        }
    }

    /// Display name + method (requests only) for a tab / palette row.
    pub fn label(&self, item: Item) -> Option<(String, Option<Method>)> {
        match item {
            Item::Request(id) => self.request(id).map(|r| (r.name.clone(), Some(r.method))),
            Item::Folder(id) => self.folder(id).map(|f| (f.name.clone(), None)),
        }
    }

    /// Child folders of `parent`, in sort order.
    pub fn child_folders(&self, parent: Option<Id>) -> impl Iterator<Item = &Folder> {
        self.folders.iter().filter(move |f| f.parent_id == parent)
    }

    /// Requests directly inside `folder`, in sort order.
    pub fn child_requests(&self, folder: Option<Id>) -> impl Iterator<Item = &RequestSummary> {
        self.requests.iter().filter(move |r| r.folder_id == folder)
    }

    /// Folder ids from the root down to (and including) `folder`.
    pub fn folder_path(&self, folder: Option<Id>) -> Vec<Id> {
        let mut path = Vec::new();
        let mut cur = folder;
        while let Some(id) = cur {
            if path.contains(&id) {
                break; // corrupt data guard
            }
            path.push(id);
            cur = self.folder(id).and_then(|f| f.parent_id);
        }
        path.reverse();
        path
    }

    /// "Parent / Child" breadcrumb for a folder (empty for root).
    pub fn folder_breadcrumb(&self, folder: Option<Id>) -> String {
        self.folder_path(folder)
            .iter()
            .filter_map(|id| self.folder(*id).map(|f| f.name.as_str()))
            .collect::<Vec<_>>()
            .join(" / ")
    }

    /// True if `folder` is `ancestor` or nested inside it.
    pub fn is_within(&self, folder: Option<Id>, ancestor: Id) -> bool {
        self.folder_path(folder).contains(&ancestor)
    }

    /// Number of requests inside `folder` and all its sub-folders.
    pub fn request_count_within(&self, folder: Id) -> usize {
        self.requests.iter().filter(|r| self.is_within(r.folder_id, folder)).count()
    }
}
