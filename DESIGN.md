# slopman — design brief

A small, fast, always-open HTTP client (Insomnia/Postman without the testing bloat), built with
Rust + GPUI 0.3 + gpui-component 1.0, storing everything in SQLite.

## Goals
- Low idle CPU (0% when nothing happens: no polling timers, no animation loops) and low memory.
- Clean, sleek, Zed-like look (see "Visual style").
- Folders (nestable) with per-folder variables, default headers and auth that descendants inherit.
- Requests: method, url, query params, headers, body (none / JSON / text / form-urlencoded), auth.
- Response: status, time, size, pretty JSON with syntax highlighting, raw view, headers, copy.
- `{{var}}` substitution everywhere (url, params, headers, body, auth fields).
- Persist everything immediately (autosave, debounced ~300ms on edits). Last response per request
  is stored and shown again when the request is reopened.

## Workspace layout & ownership
| Path | Owner | What |
|---|---|---|
| `crates/core/` | core agent | models, SQLite (`db.rs`), `vars.rs`, `http.rs` (ureq). Pure Rust, unit-tested. |
| `src/main.rs`, `src/app.rs`, `src/sidebar.rs`, `src/theme.rs`, `src/state.rs` | shell agent | window, title bar, sidebar tree, tabs, keybindings, theme |
| `src/request_view.rs`, `src/response_view.rs`, `src/kv_editor.rs`, `src/folder_view.rs` | request agent | request editor, response viewer, key/value editor, folder settings |

`crates/core/src/models.rs` and the public signatures in `crates/core/src/{db,http,vars}.rs` are
the shared contract. Do not change them without a very good reason; additions are fine.
The public API of `RequestView` / `FolderView` (constructor, events, `send`, `focus_url`,
`request_id`, `folder_id`) is the contract between the shell and the request agent.

The database is a GPUI global: `crate::state::db(cx) -> Rc<Db>` (main thread only).
HTTP runs off the main thread: `cx.background_spawn(async move { slopman_core::http::execute(..) })`
then update the entity with the result (via `cx.spawn` / `this.update`).

## Visual style (Zed-like)
Dark, neutral, flat, dense, quiet. No gradients, no shadows except on popovers, no big radii.
- Background (main editor area): `#1e1f22`
- Sidebar / title bar / status bar / tab bar: `#18191b`
- Elevated (popovers, inputs on hover, selected rows): `#26282c`; active/selected row `#2b2d31`
- Borders / dividers: `#2a2c30` (1px hairlines everywhere instead of boxes)
- Text: `#d4d6db`; muted text `#8b8e96`; placeholder `#5c5f66`
- Accent (focus rings, primary Send button, links): `#4f8ff7` (muted blue)
- Method colors and status colors: see `src/theme.rs` (`method_color`, `status_color`).
- Radii: 4px (inputs, buttons), 6px popovers. Row height ~26px in the sidebar. Font 13px UI,
  12.5–13px mono for code (system mono, e.g. "Menlo"/"SF Mono" via theme mono font).
- Text-only / ghost buttons by default; only Send is a filled accent button.
- Section headers in the sidebar are small muted text (like Zed's "Projects", "Threads").
- macOS: transparent title bar with traffic lights, content drawn under it (like Zed).

## Library notes (gpui 0.3 / gpui-component 1.0 are newer than your training data — read the source!)
Sources are in `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`:
`gpui-0.3.0`, `gpui-component-1.0.0` (styled components), `gpui-base-1.0.0` (behaviour: input engine, Root, ...).
- Bootstrapping: `gpui_platform::application().run(..)`, `cx.open_window(..)` returns a `Task` → `.detach()`.
  Root view must be `gpui_component::Root::new(view, window, cx)`; call `gpui_component::init(cx)` first.
- Single line input: `gpui_component::input::{InputState, Input}`; `InputState::new(window, cx).placeholder(..)`,
  `.default_value(..)`, `.set_value(v, window, cx)`, `.value()`; subscribe to `InputEvent::{Change, PressEnter{..}, Focus, Blur}`.
- Code editor: `gpui_component::input::{EditorState, Editor}`; `EditorState::new(window, cx).language("json")`
  (tree-sitter JSON highlighting is enabled via the `tree-sitter` feature), `.searchable(true)`, `.soft_wrap(..)`,
  `Editor::new(&state).readonly(true)`.
- Multi-line plain: `TextareaState` / `Textarea`.
- Other components: `button`, `select`, `tab`, `menu` (context menus / dropdown menus), `dialog`, `notification`,
  `tooltip`, `resizable` (`h_resizable`), `tree`, `sidebar`, `switch`, `checkbox`, `kbd`, `title_bar`, `scroll`.
  Theme: `gpui_component::theme::{Theme, ThemeColor, ActiveTheme}` (`cx.theme()`), `Theme::global_mut(cx)`.
- Verify with `cargo build` (warnings are ok while iterating; finish warning-free in your files).
  You can run the app with `cargo run` briefly, but screenshots are not available in this environment.
