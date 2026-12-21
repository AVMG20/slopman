//! Request editor (url bar, params/headers/body/auth tabs) + response pane. OWNER: request agent.
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use crate::var_input::{self, VarInput, VarScope};
use gpui::*;
use gpui_component::{
    ActiveTheme as _, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Editor, EditorState, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    notification::Notification,
    resizable::{h_resizable, resizable_panel},
    v_flex,
};
use slopman_core::{BodyKind, Id, KeyValue, Method, Request, http, vars};

use crate::auth_editor::{AuthEditor, AuthEditorEvent};
use crate::inherit::{Inherited, inherited_from};
use crate::kv_editor::{KvEditor, KvEditorEvent};
use crate::response_view::ResponseView;
use crate::state;
use crate::theme::method_color;
use crate::widgets::{TAB_BAR_H, count_badge, hint, mono, segmented, underline_tab};

actions!(request_view, [SendRequest]);

const CONTEXT: &str = "RequestView";
const SAVE_DEBOUNCE: Duration = Duration::from_millis(300);
/// Bodies larger than this are not scanned for undefined variables.
const SCAN_BODY_LIMIT: usize = 256 * 1024;

/// Registers the request view key bindings. Call once at startup.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-enter", SendRequest, Some(CONTEXT)),
        KeyBinding::new("ctrl-enter", SendRequest, Some(CONTEXT)),
    ]);
}

pub enum RequestViewEvent {
    /// Name or method changed (sidebar/tab labels must refresh).
    Changed,
    /// The user edited or sent the request (a preview tab becomes permanent).
    Edited,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfigTab {
    Params,
    Headers,
    Body,
    Auth,
}

const BODY_KINDS: [BodyKind; 6] = [
    BodyKind::None,
    BodyKind::Json,
    BodyKind::Text,
    BodyKind::Form,
    BodyKind::Multipart,
    BodyKind::File,
];
const BODY_KIND_LABELS: [&str; 6] = ["None", "JSON", "Text", "Form", "Multipart", "File"];

struct InFlight {
    _task: Task<()>,
    cancel: http::CancelToken,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub struct RequestView {
    request_id: Id,
    focus_handle: FocusHandle,
    /// Last request loaded from / written to the DB (fallback for fields this view doesn't edit).
    snapshot: Request,
    load_error: Option<String>,
    method: Method,
    /// URL without the query string (the query lives in `params`).
    base_url: String,
    body_kind: BodyKind,
    url_input: Entity<InputState>,
    url_var: VarInput,
    scope: VarScope,
    params: Entity<KvEditor>,
    headers: Entity<KvEditor>,
    form: Entity<KvEditor>,
    body_editor: Entity<EditorState>,
    /// Path of the file body (`BodyKind::File`).
    file_input: Entity<InputState>,
    file_var: VarInput,
    /// Size of the body file, or why it can't be read (None when no path is set).
    file_status: Option<Result<u64, String>>,
    /// The JSON body doesn't parse (shown next to the Format button).
    json_invalid: bool,
    auth: Entity<AuthEditor>,
    response: Entity<ResponseView>,
    tab: ConfigTab,
    inherited: Inherited,
    undefined_vars: Vec<String>,
    dirty: bool,
    save_task: Option<Task<()>>,
    in_flight: Option<InFlight>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<RequestViewEvent> for RequestView {}

impl Focusable for RequestView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl RequestView {
    pub fn new(request_id: Id, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let db = state::db(cx);
        let (mut request, load_error) = match db.get_request(request_id) {
            Ok(r) => (r, None),
            Err(e) => (Request { id: request_id, ..Default::default() }, Some(format!("{e:#}"))),
        };
        // Normalize: a query string stored in the url moves into the params.
        let (_, query) = split_query(&request.url);
        let base_url = strip_query(&request.url);
        if let Some(q) = query {
            let mut params = parse_query(q);
            params.extend(request.params.drain(..));
            request.params = params;
        }
        let display_url = compose_url(&base_url, &request.params);

        let url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://api.example.com or {{base_url}}/path")
                .default_value(display_url)
        });
        let scope = var_input::new_scope();
        let url_var = VarInput::attach(&url_input, &scope, window, cx);
        let params = cx.new(|cx| KvEditor::new(window, cx).with_vars(&scope, window, cx));
        let headers = cx.new(|cx| KvEditor::new(window, cx).case_insensitive(true).with_vars(&scope, window, cx));
        let form = cx.new(|cx| KvEditor::new(window, cx).with_vars(&scope, window, cx));
        params.update(cx, |kv, cx| kv.set_rows(&request.params, window, cx));
        headers.update(cx, |kv, cx| kv.set_rows(&request.headers, window, cx));
        form.update(cx, |kv, cx| kv.set_rows(&request.form, window, cx));
        let is_json = request.body_kind != BodyKind::Text;
        let body_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(if is_json { "json" } else { "text" })
                .soft_wrap(!is_json)
                .default_value(request.body.clone())
        });
        let file_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("/path/to/file or {{dir}}/file.bin")
                .default_value(request.body_file.clone())
        });
        let file_var = VarInput::attach(&file_input, &scope, window, cx);
        let auth = cx.new(|cx| AuthEditor::new(&request.auth, window, cx).with_vars(&scope, window, cx));
        let response = cx.new(|cx| ResponseView::new(window, cx));
        if let Ok(Some(last)) = db.last_response(request_id) {
            response.update(cx, |r, cx| r.set_response(last, window, cx));
        }

        let focus_handle = cx.focus_handle();
        let mut subs = vec![
            cx.subscribe_in(&url_input, window, |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => this.on_url_changed(window, cx),
                InputEvent::PressEnter { secondary: false, .. } => this.send(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&params, window, |this, _, _: &KvEditorEvent, window, cx| {
                this.on_params_changed(window, cx)
            }),
            cx.subscribe(&headers, |this, _, _: &KvEditorEvent, cx| this.schedule_save(cx)),
            cx.subscribe(&form, |this, _, _: &KvEditorEvent, cx| this.schedule_save(cx)),
            cx.subscribe(&auth, |this, _, _: &AuthEditorEvent, cx| this.schedule_save(cx)),
            cx.subscribe(&body_editor, |this, _, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    this.check_json(cx);
                    this.schedule_save(cx)
                }
            }),
            cx.subscribe(&file_input, |this, _, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    this.schedule_save(cx)
                }
            }),
            cx.on_focus_in(&focus_handle, window, |this, _, cx| this.refresh_inherited(cx)),
        ];
        subs.push(cx.on_release(|this, cx| {
            this.write_to_db(cx);
        }));

        let mut this = Self {
            request_id,
            focus_handle,
            method: request.method,
            base_url,
            body_kind: request.body_kind.clone(),
            snapshot: request,
            load_error,
            url_input,
            url_var,
            scope,
            params,
            headers,
            form,
            body_editor,
            file_input,
            file_var,
            file_status: None,
            json_invalid: false,
            auth,
            response,
            tab: ConfigTab::Params,
            inherited: Inherited::default(),
            undefined_vars: Vec::new(),
            dirty: false,
            save_task: None,
            in_flight: None,
            _subs: subs,
        };
        this.tab = this.initial_tab(cx);
        this.check_json(cx);
        let weak = cx.weak_entity();
        this.scope.borrow_mut().on_edit = Some(Rc::new(move |name: &str, value: &str, window: &mut Window, cx: &mut App| {
            let Some(view) = weak.upgrade() else { return };
            let target = view.read(cx).inherited.var_source(name).or(view.read(cx).inherited.home.as_ref().map(|h| h.0));
            let Some(folder) = target else { return };
            match crate::inherit::set_folder_var(&state::db(cx), folder, name, value) {
                Ok(()) => {
                    view.update(cx, |this, cx| this.refresh_inherited(cx));
                    crate::app::reload_folder_tab(folder, window, cx);
                }
                Err(e) => window.push_notification(Notification::error(format!("Could not save variable: {e:#}")), cx),
            }
        }));
        this.refresh_inherited(cx);
        this
    }

    #[allow(dead_code)] // public API for the shell
    pub fn request_id(&self) -> Id {
        self.request_id
    }

    /// Sends the request (same as clicking Send / cmd-enter). Sending again while a request is in
    /// flight aborts the previous one.
    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.in_flight = None;
        cx.emit(RequestViewEvent::Edited);
        self.save_now(cx);
        let db = state::db(cx);
        let request = self.current_request(cx);
        let display_url = self.url_input.read(cx).value().to_string();
        let prepared = db.resolve_context(&request).and_then(|ctx| http::prepare(&request, &ctx));
        let prepared = match prepared {
            Ok(p) => p,
            Err(e) => {
                self.response.update(cx, |r, cx| r.set_error(format!("{e:#}"), display_url, cx));
                cx.notify();
                return;
            }
        };
        let url = prepared.url.clone();
        self.response.update(cx, |r, cx| r.set_loading(url.clone(), cx));
        let options = http::HttpOptions {
            insecure: state::insecure_tls(cx),
            timeout: state::request_timeout(cx),
            ..Default::default()
        };
        let request_id = self.request_id;
        let cancel = http::CancelToken::new();
        let cancel_bg = cancel.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { http::execute_cancellable(&prepared, &options, &cancel_bg) })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.in_flight = None;
                match result {
                    Ok(resp) => {
                        if let Err(e) = state::db(cx).save_response(request_id, &resp) {
                            eprintln!("slopman: failed to save response: {e:#}");
                        }
                        this.response.update(cx, |r, cx| r.set_response(resp, window, cx));
                    }
                    Err(e) => this.response.update(cx, |r, cx| r.set_error(format!("{e:#}"), url, cx)),
                }
                cx.notify();
            })
            .ok();
        });
        self.in_flight = Some(InFlight { _task: task, cancel });
        cx.notify();
    }

    /// Cancel the in-flight request and abort its underlying socket.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.in_flight.take().is_some() {
            self.response.update(cx, |r, cx| r.cancel_loading(cx));
            cx.notify();
        }
    }

    /// Focus the URL input (used right after creating a new request).
    pub fn focus_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.url_input.update(cx, |s, cx| s.focus(window, cx));
    }

    fn initial_tab(&self, cx: &App) -> ConfigTab {
        if self.body_kind != BodyKind::None {
            ConfigTab::Body
        } else if self.params.read(cx).count(cx) == 0 && self.headers.read(cx).count(cx) > 0 {
            ConfigTab::Headers
        } else {
            ConfigTab::Params
        }
    }

    // ---- editing ---------------------------------------------------------------------------

    fn on_url_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.url_input.read(cx).value().to_string();
        let (_, query) = split_query(&text);
        self.base_url = strip_query(&text);
        let parsed = query.map(parse_query).unwrap_or_default();
        let old = self.params.read(cx).rows(cx);
        let merged = merge_params(old, parsed);
        self.params.update(cx, |kv, cx| kv.set_rows(&merged, window, cx));
        self.schedule_save(cx);
    }

    fn on_params_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.params.read(cx).rows(cx);
        let url = compose_url(&self.base_url, &rows);
        if self.url_input.read(cx).value().as_ref() != url {
            self.url_input.update(cx, |s, cx| s.set_value(url, window, cx));
            self.url_var.refresh(cx);
        }
        self.schedule_save(cx);
    }

    fn set_method(&mut self, method: Method, cx: &mut Context<Self>) {
        if self.method != method {
            self.method = method;
            self.dirty = true;
            cx.emit(RequestViewEvent::Edited);
            self.save_now(cx);
            cx.notify();
        }
    }

    fn set_body_kind(&mut self, kind: BodyKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.body_kind == kind {
            return;
        }
        let json = kind == BodyKind::Json;
        if matches!(kind, BodyKind::Json | BodyKind::Text) {
            self.body_editor.update(cx, |e, cx| {
                e.set_highlighter(if json { "json" } else { "text" }, cx);
                e.set_soft_wrap(!json, window, cx);
            });
        }
        self.body_kind = kind;
        self.check_json(cx);
        self.schedule_save(cx);
        cx.notify();
    }

    /// Flags a JSON body that doesn't parse. `{{vars}}` count as valid values, so
    /// `{"id": {{id}}}` and `{"name": "{{name}}"}` are both fine.
    fn check_json(&mut self, cx: &mut Context<Self>) {
        let invalid = self.body_kind == BodyKind::Json && {
            let body = self.body_editor.read(cx).value();
            body.len() <= SCAN_BODY_LIMIT && !body.trim().is_empty() && {
                let mut text = String::with_capacity(body.len());
                let mut last = 0;
                for (range, _) in var_input::find_vars(&body) {
                    text.push_str(&body[last..range.start]);
                    text.push('0');
                    last = range.end;
                }
                text.push_str(&body[last..]);
                // Also try the raw body: a literal `{{` inside a JSON string can make the
                // replacement swallow real JSON.
                serde_json::from_str::<serde_json::Value>(&text).is_err()
                    && serde_json::from_str::<serde_json::Value>(&body).is_err()
            }
        };
        if invalid != self.json_invalid {
            self.json_invalid = invalid;
            cx.notify();
        }
    }

    /// Pick the file sent as the body.
    fn choose_body_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            this.update_in(cx, |this, window, cx| {
                let path = path.display().to_string();
                this.file_input.update(cx, |s, cx| s.set_value(path, window, cx));
                this.file_var.refresh(cx);
                this.schedule_save(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Pick files and add them as multipart rows (`name = @path`).
    fn add_multipart_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            if paths.is_empty() {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                let mut rows = this.form.read(cx).rows(cx);
                rows.extend(paths.iter().map(|p| KeyValue::new("file", format!("@{}", p.display()))));
                this.form.update(cx, |kv, cx| kv.set_rows(&rows, window, cx));
                this.schedule_save(cx);
            })
            .ok();
        })
        .detach();
    }

    fn format_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.body_editor.read(cx).value().to_string();
        if let Some(pretty) = http::pretty_json(&body) {
            if pretty != body {
                self.body_editor.update(cx, |e, cx| e.replace_all(pretty, window, cx));
                self.schedule_save(cx);
            }
        } else {
            window.push_notification("Body is not valid JSON", cx);
        }
    }

    fn copy_curl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_now(cx);
        let request = self.current_request(cx);
        let db = state::db(cx);
        match db.resolve_context(&request).and_then(|ctx| http::prepare(&request, &ctx)) {
            Ok(prepared) => {
                cx.write_to_clipboard(ClipboardItem::new_string(http::to_curl(&prepared)));
                window.push_notification("Copied as cURL", cx);
            }
            Err(e) => window.push_notification(format!("Cannot build request: {e:#}"), cx),
        }
    }

    fn copy_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.current_request(cx);
        let db = state::db(cx);
        let url = match db.resolve_context(&request).and_then(|ctx| http::prepare(&request, &ctx)) {
            Ok(prepared) => prepared.url,
            Err(_) => self.url_input.read(cx).value().to_string(),
        };
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        window.push_notification("Copied URL", cx);
    }

    // ---- persistence -----------------------------------------------------------------------

    /// The request as currently edited. Fields this view doesn't edit (name, folder, sort) come
    /// from the DB so edits made elsewhere (rename, move) are not clobbered.
    fn current_request(&self, cx: &App) -> Request {
        let mut req = state::db(cx).get_request(self.request_id).unwrap_or_else(|_| self.snapshot.clone());
        req.method = self.method;
        req.url = self.base_url.clone();
        req.params = self.params.read(cx).rows(cx);
        req.headers = self.headers.read(cx).rows(cx);
        req.body_kind = self.body_kind.clone();
        req.body = self.body_editor.read(cx).value().to_string();
        req.form = self.form.read(cx).rows(cx);
        req.body_file = self.file_input.read(cx).value().to_string();
        req.auth = self.auth.read(cx).auth(cx);
        req
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        cx.emit(RequestViewEvent::Edited);
        let timer = cx.background_executor().timer(SAVE_DEBOUNCE);
        self.save_task = Some(cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| this.save_now(cx)).ok();
        }));
    }

    pub fn flush(&mut self, cx: &mut Context<Self>) {
        self.save_now(cx);
    }

    fn save_now(&mut self, cx: &mut Context<Self>) {
        self.save_task = None;
        if self.write_to_db(cx) {
            cx.emit(RequestViewEvent::Changed);
        }
        self.update_undefined_vars(cx);
        cx.notify();
    }

    /// Writes pending edits. Returns true if the method or name changed.
    fn write_to_db(&mut self, cx: &App) -> bool {
        if !self.dirty || self.load_error.is_some() {
            return false;
        }
        let request = self.current_request(cx);
        if let Err(e) = state::db(cx).update_request(&request) {
            eprintln!("slopman: failed to save request {}: {e:#}", self.request_id);
            return false;
        }
        self.dirty = false;
        let changed = request.method != self.snapshot.method || request.name != self.snapshot.name;
        self.snapshot = request;
        changed
    }

    /// Re-read what this request inherits from its folders (cheap; runs when the view gains focus).
    fn refresh_inherited(&mut self, cx: &mut Context<Self>) {
        let db = state::db(cx);
        let folder_id = db.get_request(self.request_id).map(|r| r.folder_id).unwrap_or(self.snapshot.folder_id);
        self.inherited = inherited_from(&db, folder_id);
        let headers = self.inherited.headers.clone();
        self.headers.update(cx, |kv, cx| kv.set_inherited(headers, cx));
        let hint = self.inherited.auth_hint.clone();
        self.auth.update(cx, |a, cx| a.set_inherited_hint(hint, cx));
        let vars = self.inherited.vars();
        {
            let mut scope = self.scope.borrow_mut();
            scope.sources = self.inherited.var_sources();
            scope.home = self.inherited.home.as_ref().map(|h| h.1.clone());
        }
        if self.scope.borrow().vars != vars {
            self.scope.borrow_mut().vars = vars;
            self.url_var.refresh(cx);
            self.file_var.refresh(cx);
            for kv in [&self.params, &self.headers, &self.form] {
                kv.update(cx, |kv, cx| kv.refresh_vars(cx));
            }
            self.auth.update(cx, |a, cx| a.refresh_vars(cx));
        }
        self.update_undefined_vars(cx);
    }

    fn update_undefined_vars(&mut self, cx: &mut Context<Self>) {
        let mut text = self.url_input.read(cx).value().to_string();
        let mut push_rows = |rows: Vec<KeyValue>| {
            for r in rows.into_iter().filter(|r| r.enabled) {
                text.push('\n');
                text.push_str(&r.key);
                text.push('\n');
                text.push_str(&r.value);
            }
        };
        push_rows(self.headers.read(cx).rows(cx));
        match self.body_kind {
            BodyKind::Form | BodyKind::Multipart => push_rows(self.form.read(cx).rows(cx)),
            BodyKind::File => {
                text.push('\n');
                text.push_str(&self.file_input.read(cx).value());
            }
            BodyKind::Json | BodyKind::Text => {
                let body = self.body_editor.read(cx).value();
                if body.len() <= SCAN_BODY_LIMIT {
                    text.push('\n');
                    text.push_str(&body);
                }
            }
            BodyKind::None => {}
        }
        match self.auth.read(cx).auth(cx) {
            slopman_core::Auth::Bearer { token } => text.push_str(&format!("\n{token}")),
            slopman_core::Auth::Basic { username, password } => {
                text.push_str(&format!("\n{username}\n{password}"))
            }
            slopman_core::Auth::ApiKey { key, value, .. } => text.push_str(&format!("\n{key}\n{value}")),
            _ => {}
        }
        self.update_file_status(cx);
        let mut undefined = vars::undefined_variables(&text, &self.inherited.vars());
        let mut seen = std::collections::HashSet::new();
        undefined.retain(|v| seen.insert(v.clone()));
        if undefined != self.undefined_vars {
            self.undefined_vars = undefined;
            cx.notify();
        }
    }

    /// Stat the body file (after variable substitution) so the body tab can show its size.
    fn update_file_status(&mut self, cx: &mut Context<Self>) {
        let raw = self.file_input.read(cx).value().to_string();
        let status = if self.body_kind != BodyKind::File || raw.trim().is_empty() {
            None
        } else {
            let path = http::expand_path(&vars::substitute(&raw, &self.inherited.vars()));
            Some(match std::fs::metadata(&path) {
                Ok(m) if m.is_file() => Ok(m.len()),
                Ok(_) => Err("Not a file".to_string()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err("File not found".to_string()),
                Err(e) => Err(format!("Cannot read file: {e}")),
            })
        };
        if status != self.file_status {
            self.file_status = status;
            cx.notify();
        }
    }

    // ---- rendering -------------------------------------------------------------------------

    fn render_url_bar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let font = mono(cx);
        let url_focused = self.url_input.read(cx).focus_handle(cx).is_focused(window);
        let in_flight = self.in_flight.is_some();
        let method = self.method;
        let weak = cx.entity().downgrade();

        let method_button = Button::new("method")
            .ghost()
            .compact()
            .dropdown_caret(true)
            .child(
                div()
                    .w(px(58.))
                    .font_family(font.clone())
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(method_color(method))
                    .child(method.as_str()),
            )
            .dropdown_menu({
                let weak = weak.clone();
                move |mut menu, _, _| {
                    for m in Method::ALL {
                        let weak = weak.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, cx| {
                                div()
                                    .font_family(mono(cx))
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(method_color(m))
                                    .child(m.as_str())
                            })
                            .checked(m == method)
                            .on_click(move |_, _, cx| {
                                weak.update(cx, |this, cx| this.set_method(m, cx)).ok();
                            }),
                        );
                    }
                    menu.min_w(px(140.))
                }
            });

        let more = Button::new("more").ghost().icon(IconName::Ellipsis).dropdown_menu({
            let weak = weak.clone();
            move |menu, _, cx| {
                let (w1, w2, w3) = (weak.clone(), weak.clone(), weak.clone());
                let insecure = state::insecure_tls(cx);
                let timeout = state::request_timeout(cx).as_secs();
                let menu = menu.item(PopupMenuItem::new("Copy as cURL").icon(IconName::Copy).on_click(
                    move |_, window, cx| {
                        w1.update(cx, |this, cx| this.copy_curl(window, cx)).ok();
                    },
                ))
                .item(PopupMenuItem::new("Copy URL").on_click(move |_, window, cx| {
                    w2.update(cx, |this, cx| this.copy_url(window, cx)).ok();
                }))
                .separator()
                .item(
                    PopupMenuItem::new("Allow insecure TLS")
                        .checked(insecure)
                        .on_click(move |_, _, cx| {
                            state::set_insecure_tls(cx, !insecure);
                            w3.update(cx, |_, cx| cx.notify()).ok();
                        }),
                )
                .separator()
                .label("Timeout");
                state::TIMEOUT_CHOICES.into_iter().fold(menu, |menu, secs| {
                    let label = if secs < 60 { format!("{secs} seconds") } else { format!("{} minutes", secs / 60) };
                    let label = if secs == 60 { "1 minute".to_string() } else { label };
                    menu.item(PopupMenuItem::new(label).checked(secs == timeout).on_click(move |_, _, cx| {
                        state::set_request_timeout(cx, secs);
                    }))
                })
            }
        });

        let send = if in_flight {
            Button::new("send")
                .label("Cancel")
                .w(px(76.))
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
        } else {
            Button::new("send")
                .primary()
                .label("Send")
                .w(px(76.))
                .tooltip("Send (⌘↵)")
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
        };

        h_flex()
            .flex_none()
            .px_4()
            .py_3()
            .gap_3()
            .items_center()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h(px(36.))
                    .pl(px(2.))
                    .items_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(if url_focused { theme.ring } else { theme.input })
                    .bg(theme.input_background())
                    .child(method_button)
                    .child(div().w(px(1.)).h(px(16.)).bg(theme.border))
                    .child(
                        div().flex_1().min_w_0().child(
                            self.url_var.render(|input| {
                                input.appearance(false).small().font_family(font).text_size(px(14.))
                            }),
                        ),
                    ),
            )
            .child(more)
            .child(send)
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let params = count_badge(self.params.read(cx).count(cx));
        let headers = count_badge(self.headers.read(cx).count(cx));
        let body = match self.body_kind {
            BodyKind::None => None,
            BodyKind::Json => Some("JSON".into()),
            BodyKind::Text => Some("Text".into()),
            BodyKind::Form => Some("Form".into()),
            BodyKind::Multipart => Some("Multipart".into()),
            BodyKind::File => Some("File".into()),
        };
        let auth = self.auth.read(cx).badge().map(SharedString::from);
        let tabs = [
            (ConfigTab::Params, "Params", params),
            (ConfigTab::Headers, "Headers", headers),
            (ConfigTab::Body, "Body", body),
            (ConfigTab::Auth, "Auth", auth),
        ];
        h_flex()
            .h(TAB_BAR_H)
            .flex_none()
            .px_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(tabs.into_iter().map(|(tab, label, badge)| {
                underline_tab(label, label, badge, self.tab == tab, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.tab = tab;
                        cx.notify();
                    },
                ))
            }))
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected = BODY_KINDS.iter().position(|k| *k == self.body_kind).unwrap_or(0);
        let weak = cx.entity().downgrade();
        let toolbar = h_flex()
            .flex_none()
            .px_4()
            .py_3()
            .gap_3()
            .items_center()
            .child(segmented(
                "body-kind",
                &BODY_KIND_LABELS,
                selected,
                move |ix, window, cx| {
                    weak.update(cx, |this, cx| this.set_body_kind(BODY_KINDS[ix].clone(), window, cx)).ok();
                },
                cx,
            ))
            .child(div().flex_1())
            .when(self.body_kind == BodyKind::Json && self.json_invalid, |this| {
                this.child(div().text_size(px(12.)).text_color(cx.theme().danger).child("Invalid JSON"))
            })
            .when(self.body_kind == BodyKind::Multipart, |this| {
                this.child(
                    Button::new("add-files")
                        .ghost()
                        .small()
                        .label("Add files…")
                        .on_click(cx.listener(|this, _, window, cx| this.add_multipart_files(window, cx))),
                )
            })
            .when(self.body_kind == BodyKind::Json, |this| {
                this.child(
                    Button::new("format-json")
                        .ghost()
                        .small()
                        .label("Format")
                        .on_click(cx.listener(|this, _, window, cx| this.format_body(window, cx))),
                )
            });
        let content: AnyElement = match self.body_kind {
            BodyKind::None => {
                div().px_4().py_3().child(hint("This request has no body.", cx)).into_any_element()
            }
            BodyKind::Json | BodyKind::Text => div()
                .size_full()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(Editor::new(&self.body_editor).bordered(false).appearance(false).h(relative(1.)))
                .into_any_element(),
            BodyKind::Form | BodyKind::Multipart => div()
                .id("form-scroll")
                .size_full()
                .overflow_y_scroll()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(self.form.clone())
                .when(self.body_kind == BodyKind::Multipart, |this| {
                    this.child(div().px_4().py_3().child(hint(
                        "Start a value with @ to send a file (e.g. @~/Desktop/photo.png); use \\@ for a literal @",
                        cx,
                    )))
                })
                .into_any_element(),
            BodyKind::File => {
                let theme = cx.theme();
                let status = match &self.file_status {
                    None => hint("The file is sent as the raw body. Content-Type is guessed from the extension.", cx),
                    Some(Ok(size)) => hint(crate::response_view::format_size(*size), cx),
                    Some(Err(e)) => div().text_size(px(12.)).text_color(theme.danger).child(e.clone()),
                };
                v_flex()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().flex_1().min_w_0().child(
                                self.file_var.render(|input| input.small().font_family(mono(cx))),
                            ))
                            .child(
                                Button::new("choose-file")
                                    .small()
                                    .label("Choose…")
                                    .on_click(cx.listener(|this, _, window, cx| this.choose_body_file(window, cx))),
                            ),
                    )
                    .child(status)
                    .into_any_element()
            }
        };
        v_flex()
            .size_full()
            .child(toolbar)
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    fn render_config(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let content: AnyElement = match self.tab {
            ConfigTab::Params => div()
                .id("params-scroll")
                .size_full()
                .overflow_y_scroll()
                .child(self.params.clone())
                .into_any_element(),
            ConfigTab::Headers => div()
                .id("headers-scroll")
                .size_full()
                .overflow_y_scroll()
                .child(self.headers.clone())
                .into_any_element(),
            ConfigTab::Body => self.render_body(cx),
            ConfigTab::Auth => div()
                .id("auth-scroll")
                .size_full()
                .overflow_y_scroll()
                .p_3()
                .child(self.auth.clone())
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .min_w_0()
            .child(self.render_tabs(cx))
            .child(div().flex_1().min_h_0().child(content))
    }
}

impl Render for RequestView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let root = v_flex()
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &SendRequest, window, cx| this.send(window, cx)))
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground);

        if let Some(err) = &self.load_error {
            return root.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .child(div().text_size(px(13.)).text_color(theme.muted_foreground).child("Request not found"))
                    .child(hint(err.clone(), cx)),
            );
        }

        let undefined = (!self.undefined_vars.is_empty()).then(|| {
            let list =
                self.undefined_vars.iter().map(|v| format!("{{{{{v}}}}}")).collect::<Vec<_>>().join(", ");
            h_flex()
                .flex_none()
                .px_3()
                .pb_2()
                .mt(px(-4.))
                .gap_1()
                .text_size(px(12.))
                .text_color(theme.warning.opacity(0.8))
                .child(format!("Undefined: {list}"))
        });

        let border = theme.border;
        root.child(self.render_url_bar(window, cx)).children(undefined).child(
            div().flex_1().min_h_0().border_t_1().border_color(border).child(
                h_resizable("request-split")
                    .child(
                        resizable_panel()
                            .size(px(480.))
                            .size_range(px(260.)..Pixels::MAX)
                            .child(self.render_config(cx)),
                    )
                    .child(resizable_panel().size_range(px(260.)..Pixels::MAX).child(self.response.clone())),
            ),
        )
    }
}

// ---- url <-> params helpers ----------------------------------------------------------------

/// Splits "base?query#frag" into ("base", Some("query")), ignoring any "#frag".
pub fn split_query(url: &str) -> (&str, Option<&str>) {
    let without_frag = url.split_once('#').map_or(url, |(u, _)| u);
    match without_frag.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (without_frag, None),
    }
}

/// Removes `?query` from a URL while preserving any `#fragment`.
pub fn strip_query(url: &str) -> String {
    let (without_frag, frag) = match url.find('#') {
        Some(i) => url.split_at(i),
        None => (url, ""),
    };
    let base = without_frag.split_once('?').map_or(without_frag, |(b, _)| b);
    format!("{base}{frag}")
}

/// Parses a raw query string into enabled params (percent-escapes are decoded, `+` is kept).
pub fn parse_query(query: &str) -> Vec<KeyValue> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            KeyValue::new(percent_decode(k), percent_decode(v))
        })
        .collect()
}

/// Builds the url shown in the url bar from the base url and the enabled params,
/// keeping any `#fragment` at the end.
pub fn compose_url(base: &str, params: &[KeyValue]) -> String {
    let pairs: Vec<String> = params
        .iter()
        .filter(|p| p.enabled && !(p.key.is_empty() && p.value.is_empty()))
        .map(|p| {
            let key = escape(&p.key, true);
            if p.value.is_empty() { key } else { format!("{key}={}", escape(&p.value, false)) }
        })
        .collect();
    if pairs.is_empty() {
        return base.to_string();
    }
    let (base, frag) = match base.find('#') {
        Some(i) => base.split_at(i),
        None => (base, ""),
    };
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}{}{frag}", pairs.join("&"))
}

/// New params after the url's query changed: disabled rows keep their position, enabled rows
/// are replaced in order by the parsed ones; extra parsed params are appended.
pub fn merge_params(old: Vec<KeyValue>, parsed: Vec<KeyValue>) -> Vec<KeyValue> {
    let mut parsed = parsed.into_iter();
    let mut out = Vec::new();
    for row in old {
        if !row.enabled {
            out.push(row);
        } else if row.key.is_empty() && row.value.is_empty() {
            continue;
        } else if let Some(p) = parsed.next() {
            out.push(p);
        }
    }
    out.extend(parsed);
    out
}

/// Minimal escaping so that `parse_query(compose_url(..))` round-trips: only `&`, `#`, `=` (in
/// keys) and `%` followed by two hex digits are escaped; everything else is shown as typed.
fn escape(s: &str, is_key: bool) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    for (i, ch) in s.char_indices() {
        match ch {
            '&' => out.push_str("%26"),
            '#' => out.push_str("%23"),
            '=' if is_key => out.push_str("%3D"),
            '%' if bytes.len() > i + 2
                && bytes[i + 1].is_ascii_hexdigit()
                && bytes[i + 2].is_ascii_hexdigit() =>
            {
                out.push_str("%25")
            }
            _ => out.push(ch),
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui::*` exports a `test` attribute; use the std one.
    use core::prelude::v1::test;

    fn kv(k: &str, v: &str, enabled: bool) -> KeyValue {
        KeyValue { key: k.into(), value: v.into(), enabled }
    }

    #[test]
    fn split_and_parse() {
        assert_eq!(split_query("http://x/a"), ("http://x/a", None));
        assert_eq!(split_query("http://x/a?b=1&c"), ("http://x/a", Some("b=1&c")));
        assert_eq!(split_query("http://x/a#sec"), ("http://x/a", None));
        assert_eq!(split_query("http://x/a?b=1#sec"), ("http://x/a", Some("b=1")));
        assert_eq!(strip_query("http://x/a?b=1#sec"), "http://x/a#sec");
        assert_eq!(strip_query("http://x/a#sec"), "http://x/a#sec");
        assert_eq!(parse_query("b=1&c&&d=x%20y&e=a=b"), vec![
            kv("b", "1", true),
            kv("c", "", true),
            kv("d", "x y", true),
            kv("e", "a=b", true)
        ]);
        assert_eq!(parse_query("p=%zz%4"), vec![kv("p", "%zz%4", true)]);
        assert_eq!(parse_query("q={{term}}"), vec![kv("q", "{{term}}", true)]);
    }

    #[test]
    fn compose() {
        let params = vec![kv("a", "1", true), kv("off", "x", false), kv("flag", "", true), kv("", "", true)];
        assert_eq!(compose_url("{{base}}/users", &params), "{{base}}/users?a=1&flag");
        assert_eq!(compose_url("http://x", &[]), "http://x");
        assert_eq!(compose_url("http://x?z=1", &[kv("a", "b", true)]), "http://x?z=1&a=b");
        assert_eq!(compose_url("http://x/p#sec", &[kv("a", "1", true)]), "http://x/p?a=1#sec");
        assert_eq!(compose_url("http://x/p#sec", &[]), "http://x/p#sec");
    }

    #[test]
    fn round_trip() {
        let params = vec![
            kv("a&b", "c=d&e", true),
            kv("k=1", "50%", true),
            kv("pct", "%41", true),
            kv("hash", "#x y", true),
        ];
        let url = compose_url("http://x", &params);
        let (_, q) = split_query(&url);
        assert_eq!(parse_query(q.unwrap()), params);
    }

    #[test]
    fn merge_keeps_disabled() {
        let old = vec![kv("a", "1", true), kv("off", "x", false), kv("b", "2", true)];
        let parsed = vec![kv("a", "9", true), kv("b", "2", true), kv("c", "3", true)];
        assert_eq!(merge_params(old, parsed), vec![
            kv("a", "9", true),
            kv("off", "x", false),
            kv("b", "2", true),
            kv("c", "3", true)
        ]);
        let old = vec![kv("a", "1", true), kv("b", "2", true)];
        assert_eq!(merge_params(old, vec![kv("a", "1", true)]), vec![kv("a", "1", true)]);
    }
}

