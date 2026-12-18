//! Folder settings: name, variables, default headers, auth. OWNER: request agent.
use std::rc::Rc;
use std::time::Duration;

use gpui::*;
use gpui_component::{
    ActiveTheme as _, WindowExt as _,
    notification::Notification,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use slopman_core::{Folder, Id};

use crate::auth_editor::{AuthEditor, AuthEditorEvent};
use crate::inherit::inherited_from;
use crate::kv_editor::{KvEditor, KvEditorEvent};
use crate::state;
use crate::widgets::hint;

const SAVE_DEBOUNCE: Duration = Duration::from_millis(300);

pub enum FolderViewEvent {
    /// Folder name changed (sidebar/tab labels must refresh).
    Changed,
    /// The user edited the folder (a preview tab becomes permanent).
    Edited,
}

pub struct FolderView {
    folder_id: Id,
    focus_handle: FocusHandle,
    snapshot: Folder,
    load_error: Option<String>,
    name_input: Entity<InputState>,
    /// The name was edited here since the last save (otherwise the DB name wins, e.g. after a
    /// rename in the sidebar).
    name_dirty: bool,
    variables: Entity<KvEditor>,
    headers: Entity<KvEditor>,
    auth: Entity<AuthEditor>,
    scope: crate::var_input::VarScope,
    inherited: crate::inherit::Inherited,
    dirty: bool,
    save_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<FolderViewEvent> for FolderView {}

impl Focusable for FolderView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl FolderView {
    pub fn new(folder_id: Id, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let db = state::db(cx);
        let (folder, load_error) = match db.get_folder(folder_id) {
            Ok(f) => (f, None),
            Err(e) => (Folder { id: folder_id, ..Default::default() }, Some(format!("{e:#}"))),
        };
        let name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Folder name").default_value(folder.name.clone())
        });
        let scope = crate::var_input::new_scope();
        let variables =
            cx.new(|cx| KvEditor::with_placeholders("Name", "Value", window, cx).with_vars(&scope, window, cx));
        let headers = cx.new(|cx| KvEditor::new(window, cx).case_insensitive(true).with_vars(&scope, window, cx));
        variables.update(cx, |kv, cx| kv.set_rows(&folder.variables, window, cx));
        headers.update(cx, |kv, cx| kv.set_rows(&folder.headers, window, cx));
        let auth = cx.new(|cx| AuthEditor::new(&folder.auth, window, cx).with_vars(&scope, window, cx));

        let focus_handle = cx.focus_handle();
        let mut subs = vec![
            cx.subscribe(&name_input, |this, _, ev: &InputEvent, cx| match ev {
                InputEvent::Change => {
                    this.name_dirty = true;
                    this.schedule_save(cx);
                }
                InputEvent::Blur | InputEvent::PressEnter { .. } => this.save_now(cx),
                _ => {}
            }),
            cx.subscribe(&variables, |this, _, _: &KvEditorEvent, cx| {
                this.update_scope(cx);
                this.schedule_save(cx)
            }),
            cx.subscribe(&headers, |this, _, _: &KvEditorEvent, cx| this.schedule_save(cx)),
            cx.subscribe(&auth, |this, _, _: &AuthEditorEvent, cx| this.schedule_save(cx)),
            cx.on_focus_in(&focus_handle, window, |this, window, cx| this.refresh(window, cx)),
        ];
        subs.push(cx.on_release(|this, cx| {
            this.write_to_db(cx);
        }));

        let mut this = Self {
            folder_id,
            focus_handle,
            snapshot: folder,
            load_error,
            name_input,
            name_dirty: false,
            variables,
            headers,
            auth,
            scope,
            inherited: Default::default(),
            dirty: false,
            save_task: None,
            _subs: subs,
        };
        let weak = cx.weak_entity();
        this.scope.borrow_mut().on_edit = Some(Rc::new(move |name: &str, value: &str, window: &mut Window, cx: &mut App| {
            weak.update(cx, |this, cx| this.set_var(name, value, window, cx)).ok();
        }));
        this.refresh_inherited(cx);
        this
    }

    /// A variable edited from a pill: own (or new) variables change here, inherited ones in the
    /// folder that defines them.
    fn set_var(&mut self, name: &str, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut rows = self.variables.read(cx).rows(cx);
        let own = rows.iter().any(|r| r.enabled && r.key.trim() == name);
        match self.inherited.var_source(name).filter(|_| !own) {
            Some(folder) => match crate::inherit::set_folder_var(&state::db(cx), folder, name, value) {
                Ok(()) => {
                    self.refresh_inherited(cx);
                    window.defer(cx, move |window, cx| crate::app::reload_folder_tab(folder, window, cx));
                }
                Err(e) => window.push_notification(Notification::error(format!("Could not save variable: {e:#}")), cx),
            },
            None => {
                crate::inherit::set_var(&mut rows, name, value);
                self.variables.update(cx, |kv, cx| kv.set_rows(&rows, window, cx));
                self.update_scope(cx);
                self.schedule_save(cx);
            }
        }
    }

    #[allow(dead_code)] // public API for the shell
    pub fn folder_id(&self) -> Id {
        self.folder_id
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        cx.emit(FolderViewEvent::Edited);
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
            cx.emit(FolderViewEvent::Changed);
        }
    }

    /// Writes pending edits. Returns true if the name changed.
    fn write_to_db(&mut self, cx: &App) -> bool {
        if !self.dirty || self.load_error.is_some() {
            return false;
        }
        let db = state::db(cx);
        let mut folder = db.get_folder(self.folder_id).unwrap_or_else(|_| self.snapshot.clone());
        let old_name = folder.name.clone();
        if self.name_dirty {
            let name = self.name_input.read(cx).value().trim().to_string();
            if !name.is_empty() {
                folder.name = name;
            }
        }
        folder.variables = self.variables.read(cx).rows(cx);
        folder.headers = self.headers.read(cx).rows(cx);
        folder.auth = self.auth.read(cx).auth(cx);
        if let Err(e) = db.update_folder(&folder) {
            eprintln!("slopman: failed to save folder {}: {e:#}", self.folder_id);
            return false;
        }
        self.dirty = false;
        self.name_dirty = false;
        let changed = folder.name != old_name;
        self.snapshot = folder;
        changed
    }

    /// On focus: pick up changes made elsewhere (rename in the sidebar, parent folder edits).
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.name_dirty {
            if let Ok(folder) = state::db(cx).get_folder(self.folder_id) {
                if self.name_input.read(cx).value().as_ref() != folder.name {
                    self.name_input.update(cx, |s, cx| s.set_value(folder.name.clone(), window, cx));
                }
                self.snapshot.parent_id = folder.parent_id;
                self.snapshot.name = folder.name;
            }
        }
        self.refresh_inherited(cx);
    }

    fn refresh_inherited(&mut self, cx: &mut Context<Self>) {
        let db = state::db(cx);
        let inherited = inherited_from(&db, self.snapshot.parent_id);
        self.variables.update(cx, |kv, cx| kv.set_inherited(inherited.variables.clone(), cx));
        self.headers.update(cx, |kv, cx| kv.set_inherited(inherited.headers.clone(), cx));
        self.auth.update(cx, |a, cx| a.set_inherited_hint(inherited.auth_hint.clone(), cx));
        self.inherited = inherited;
        self.update_scope(cx);
    }

    /// Variables usable here: inherited ones plus this folder's own (enabled) rows.
    fn update_scope(&mut self, cx: &mut Context<Self>) {
        let own: Vec<(String, String)> = self
            .variables
            .read(cx)
            .rows(cx)
            .into_iter()
            .filter(|kv| kv.enabled && !kv.key.trim().is_empty())
            .map(|kv| (kv.key.trim().to_string(), kv.value))
            .collect();
        let name = self.name_input.read(cx).value().to_string();
        {
            let mut scope = self.scope.borrow_mut();
            scope.sources = self.inherited.var_sources();
            scope.sources.extend(own.iter().map(|(k, _)| (k.clone(), name.clone())));
            scope.home = Some(name);
        }
        let mut vars = self.inherited.vars();
        vars.extend(own);
        if self.scope.borrow().vars != vars {
            self.scope.borrow_mut().vars = vars;
            for kv in [&self.variables, &self.headers] {
                kv.update(cx, |kv, cx| kv.refresh_vars(cx));
            }
            self.auth.update(cx, |a, cx| a.refresh_vars(cx));
        }
    }
}

fn section(title: &'static str, description: &'static str, content: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .w_full()
        .gap_2()
        .child(
            v_flex()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground)
                        .child(title),
                )
                .child(hint(description, cx)),
        )
        .child(content)
}

impl Render for FolderView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let root = div()
            .id("folder-view")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .bg(theme.background)
            .text_color(theme.foreground);
        if let Some(err) = &self.load_error {
            return root.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .child(div().text_size(px(13.)).text_color(theme.muted_foreground).child("Folder not found"))
                    .child(hint(err.clone(), cx)),
            );
        }
        let border = theme.border;
        let table = |kv: &Entity<KvEditor>| div().w_full().border_t_1().border_color(border).child(kv.clone());

        root.child(
            v_flex()
                .w_full()
                .max_w(px(760.))
                .px_8()
                .pt_6()
                .pb_16()
                .gap_8()
                .child(section(
                    "Name",
                    "Shown in the sidebar.",
                    div().max_w(px(420.)).child(Input::new(&self.name_input)),
                    cx,
                ))
                .child(section(
                    "Variables",
                    "Use as {{name}} in requests inside this folder. Subfolders can override them.",
                    table(&self.variables),
                    cx,
                ))
                .child(section(
                    "Headers",
                    "Sent with every request inside this folder. Request headers with the same name win.",
                    table(&self.headers),
                    cx,
                ))
                .child(section(
                    "Auth",
                    "Default auth for requests inside this folder that use Inherit.",
                    self.auth.clone(),
                    cx,
                )),
        )
    }
}
