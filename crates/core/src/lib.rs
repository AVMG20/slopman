//! Non-UI core of slopman: data model, SQLite storage, variable resolution and HTTP execution.
pub mod db;
pub mod http;
pub mod models;
pub mod openapi;
pub mod vars;

pub use db::Db;
pub use models::*;
