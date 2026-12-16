//! What a request/folder inherits from its parent folder chain (for display in the editors).
//! OWNER: request agent.
use slopman_core::{Auth, Db, Folder, Id, KeyValue};

use crate::auth_editor::describe_auth;
use crate::kv_editor::InheritedRow;

#[derive(Clone, Debug, Default)]
pub struct Inherited {
    /// Merged default headers (nearest folder wins, case-insensitive), with their source folder.
    pub headers: Vec<InheritedRow>,
    /// Merged variables (nearest folder wins), with their source folder.
    pub variables: Vec<InheritedRow>,
    /// Text for the auth editor when its type is "Inherit".
    pub auth_hint: String,
    /// The nearest folder (the parent itself), where new variables go.
    pub home: Option<(Id, String)>,
}

impl Inherited {
    /// Variables as (name, value) pairs for `vars::substitute` / `vars::undefined_variables`.
    pub fn vars(&self) -> Vec<(String, String)> {
        self.variables.iter().map(|r| (r.key.clone(), r.value.clone())).collect()
    }

    /// (name, folder name) for each inherited variable.
    pub fn var_sources(&self) -> Vec<(String, String)> {
        self.variables.iter().map(|r| (r.key.clone(), r.source.clone())).collect()
    }

    /// Folder that defines variable `name`.
    pub fn var_source(&self, name: &str) -> Option<Id> {
        self.variables.iter().find(|r| r.key == name).map(|r| r.source_id)
    }
}

/// Sets variable `name` in a folder: updates its last enabled row, or adds one.
pub fn set_folder_var(db: &Db, folder_id: Id, name: &str, value: &str) -> anyhow::Result<()> {
    let mut folder = db.get_folder(folder_id)?;
    set_var(&mut folder.variables, name, value);
    db.update_folder(&folder)
}

/// Sets `name` in a variable list: updates its last enabled row, or adds one.
pub fn set_var(rows: &mut Vec<KeyValue>, name: &str, value: &str) {
    match rows.iter_mut().rev().find(|r| r.enabled && r.key.trim() == name) {
        Some(row) => row.value = value.to_string(),
        None => rows.push(KeyValue { key: name.to_string(), value: value.to_string(), enabled: true }),
    }
}

/// Folder chain from the root down to `folder_id` (inclusive).
pub fn folder_chain(db: &Db, folder_id: Option<Id>) -> Vec<Folder> {
    let mut chain = Vec::new();
    let mut next = folder_id;
    while let Some(id) = next {
        if chain.len() > 64 || chain.iter().any(|f: &Folder| f.id == id) {
            break;
        }
        match db.get_folder(id) {
            Ok(folder) => {
                next = folder.parent_id;
                chain.push(folder);
            }
            Err(_) => break,
        }
    }
    chain.reverse();
    chain
}

/// Everything inherited by an item whose parent folder is `parent`.
pub fn inherited_from(db: &Db, parent: Option<Id>) -> Inherited {
    let chain = folder_chain(db, parent);
    let mut out = Inherited::default();
    for folder in &chain {
        for h in folder.headers.iter().filter(|h| h.enabled && !h.key.trim().is_empty()) {
            let row = InheritedRow {
                key: h.key.clone(),
                value: h.value.clone(),
                source: folder.name.clone(),
                source_id: folder.id,
            };
            match out.headers.iter_mut().find(|r| r.key.eq_ignore_ascii_case(&h.key)) {
                Some(existing) => *existing = row,
                None => out.headers.push(row),
            }
        }
        for v in folder.variables.iter().filter(|v| v.enabled && !v.key.trim().is_empty()) {
            let row = InheritedRow {
                key: v.key.trim().to_string(),
                value: v.value.clone(),
                source: folder.name.clone(),
                source_id: folder.id,
            };
            match out.variables.iter_mut().find(|r| r.key == row.key) {
                Some(existing) => *existing = row,
                None => out.variables.push(row),
            }
        }
    }
    out.home = chain.last().map(|f| (f.id, f.name.clone()));
    out.auth_hint = match chain.iter().rev().find(|f| f.auth != Auth::Inherit) {
        Some(folder) => format!("Inherited from folder {}: {}", folder.name, describe_auth(&folder.auth)),
        None if chain.is_empty() => "No auth (top level, nothing to inherit)".into(),
        None => "No auth (no parent folder sets one)".into(),
    };
    out
}
